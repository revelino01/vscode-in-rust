#!/usr/bin/env node
'use strict';

/**
 * Phase 2 M2.4 — Real Unmodified `.vsix` Integration Gate Runner
 *
 * Modes:
 *   node tests/phase2-vsix-gate/runner.js                 (offline CI-safe tests + syntax checks)
 *   node tests/phase2-vsix-gate/runner.js --live          (download/cache 10 real .vsix from Open VSX & run live gate)
 *   node tests/phase2-vsix-gate/runner.js --live --filter prettier
 *   node tests/phase2-vsix-gate/runner.js --live --refresh
 *   node tests/phase2-vsix-gate/runner.js --syntax-check
 */

const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const GATE_DIR = __dirname;
const REPO_ROOT = path.resolve(GATE_DIR, '..', '..');
const CATALOG_PATH = path.join(GATE_DIR, 'catalog.json');

function parseArgs(argv) {
  const opts = {
    live: false,
    refresh: false,
    syntaxCheck: false,
    json: false,
    filter: null,
    help: false,
  };

  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (arg === '--live') {
      opts.live = true;
    } else if (arg === '--offline') {
      opts.live = false;
    } else if (arg === '--refresh') {
      opts.refresh = true;
    } else if (arg === '--syntax-check') {
      opts.syntaxCheck = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '--filter') {
      if (i + 1 >= argv.length) {
        throw new Error('--filter requires a substring argument');
      }
      opts.filter = argv[++i];
    } else if (arg.startsWith('--filter=')) {
      opts.filter = arg.slice('--filter='.length);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return opts;
}

function targetPlatform() {
  const map = {
    'win32:x64': 'win32-x64',
    'win32:arm64': 'win32-arm64',
    'darwin:arm64': 'darwin-arm64',
    'darwin:x64': 'darwin-x64',
    'linux:x64': 'linux-x64',
    'linux:arm64': 'linux-arm64',
  };
  return map[`${process.platform}:${process.arch}`] || 'universal';
}

function buildEnv(extra = {}) {
  const env = { ...process.env, ...extra };
  if (process.platform === 'win32') {
    const userProfile = env.USERPROFILE || os.homedir();
    const candidates = [
      path.join(userProfile, '.cargo', 'bin'),
      path.join(userProfile, 'scoop', 'apps', 'mingw', 'current', 'bin'),
      path.join(userProfile, 'scoop', 'shims'),
    ];
    const pathKey = Object.keys(env).find((k) => k.toLowerCase() === 'path') || 'PATH';
    const existing = (env[pathKey] || '').split(path.delimiter).filter(Boolean);
    const existingLower = new Set(existing.map((p) => p.toLowerCase()));
    const additions = [];
    for (const dir of candidates) {
      if (fs.existsSync(dir) && !existingLower.has(dir.toLowerCase())) {
        additions.push(dir);
      }
    }
    if (additions.length > 0) {
      env[pathKey] = [...additions, ...existing].join(path.delimiter);
    }
  }
  return env;
}

function runCommand(cmd, args, { env, cwd, jsonMode, label }) {
  const startedAt = Date.now();
  if (!jsonMode) {
    process.stdout.write(`==> ${label}: ${cmd} ${args.join(' ')}\n`);
  }
  const res = spawnSync(cmd, args, {
    cwd,
    env,
    encoding: 'utf8',
    maxBuffer: 64 * 1024 * 1024,
    stdio: jsonMode ? 'pipe' : 'inherit',
  });
  const durationMs = Date.now() - startedAt;
  const ok = !res.error && res.status === 0;
  return {
    label,
    command: `${cmd} ${args.join(' ')}`,
    ok,
    exitCode: res.status === null ? 1 : res.status,
    durationMs,
    error: res.error ? res.error.message : undefined,
    stdout: jsonMode ? (res.stdout || '') : undefined,
    stderr: jsonMode ? (res.stderr || '') : undefined,
  };
}

async function ensureCachedVsixPackages(catalog, opts) {
  const cacheDir = path.resolve(REPO_ROOT, catalog.cacheDir);
  fs.mkdirSync(cacheDir, { recursive: true });
  const plat = targetPlatform();
  const downloaded = [];

  for (const ext of catalog.extensions) {
    if (
      opts.filter &&
      !ext.id.toLowerCase().includes(opts.filter.toLowerCase()) &&
      !ext.displayName.toLowerCase().includes(opts.filter.toLowerCase())
    ) {
      continue;
    }

    const vsixPath = path.join(cacheDir, `${ext.id}.vsix`);
    const metaPath = path.join(cacheDir, `${ext.id}.meta.json`);
    if (!opts.refresh && fs.existsSync(vsixPath) && fs.statSync(vsixPath).size > 1024) {
      let version = 'cached';
      if (fs.existsSync(metaPath)) {
        try {
          version = JSON.parse(fs.readFileSync(metaPath, 'utf8')).version || 'cached';
        } catch (_) {}
      }
      if (!opts.json) {
        process.stdout.write(
          `  [CACHE] ${ext.id} v${version} (${fs.statSync(vsixPath).size} bytes)\n`
        );
      }
      downloaded.push({ id: ext.id, version, cached: true, sizeBytes: fs.statSync(vsixPath).size });
      continue;
    }

    const metaUrl = `https://open-vsx.org/api/${ext.namespace}/${ext.name}`;
    const metaRes = await fetch(metaUrl, { headers: { 'User-Agent': 'RustCode-VSIX-Gate/2.0' } });
    if (!metaRes.ok) {
      throw new Error(`Open VSX metadata fetch failed for ${ext.id}: HTTP ${metaRes.status}`);
    }
    const meta = await metaRes.json();
    const usePlatformUrl =
      meta.downloads && plat !== 'universal' && typeof meta.downloads[plat] === 'string' && meta.downloads[plat];
    const dlUrl =
      usePlatformUrl ||
      (meta.files && meta.files.download) ||
      (meta.downloads && meta.downloads.universal) ||
      meta.downloadUrl;
    if (!dlUrl) {
      throw new Error(`No Open VSX download URL found for ${ext.id}`);
    }

    const dlRes = await fetch(dlUrl, { headers: { 'User-Agent': 'RustCode-VSIX-Gate/2.0' } });
    if (!dlRes.ok) {
      throw new Error(`VSIX download failed for ${ext.id} (${dlUrl}): HTTP ${dlRes.status}`);
    }
    const buf = Buffer.from(await dlRes.arrayBuffer());
    fs.writeFileSync(vsixPath, buf);
    fs.writeFileSync(
      metaPath,
      JSON.stringify(
        {
          id: ext.id,
          namespace: meta.namespace,
          name: meta.name,
          version: meta.version,
          targetPlatform: usePlatformUrl ? plat : (meta.targetPlatform || 'universal'),
          downloadUrl: dlUrl,
          sizeBytes: buf.length,
          downloadedAt: new Date().toISOString(),
        },
        null,
        2
      )
    );
    if (!opts.json) {
      process.stdout.write(`  [DOWNLOADED] ${ext.id} v${meta.version} (${buf.length} bytes)\n`);
    }
    downloaded.push({ id: ext.id, version: meta.version, cached: false, sizeBytes: buf.length });
  }

  return downloaded;
}

function printHelp() {
  process.stdout.write(
    [
      'Usage: node tests/phase2-vsix-gate/runner.js [options]',
      '',
      'Options:',
      '  --offline              Run CI-safe offline gate harness tests (default)',
      '  --live                 Download/cache 10 real unmodified .vsix from Open VSX and run live gate',
      '  --refresh              Force re-download of cached .vsix packages when running --live',
      '  --filter <substr>      Restrict --live run to matching extension ID/name',
      '  --syntax-check         Run node --check, cargo test --no-run, and cargo clippy',
      '  --json                 Emit machine-readable JSON summary',
      '  --help, -h             Show this help message',
      '',
    ].join('\n')
  );
}

async function main() {
  let opts;
  try {
    opts = parseArgs(process.argv.slice(2));
  } catch (err) {
    process.stderr.write(`Error: ${err.message}\n`);
    process.exit(2);
  }

  if (opts.help) {
    printHelp();
    process.exit(0);
  }

  const catalog = JSON.parse(fs.readFileSync(CATALOG_PATH, 'utf8'));
  const checks = [];

  if (opts.syntaxCheck) {
    const env = buildEnv();
    checks.push(
      runCommand(process.execPath, ['--check', path.join(GATE_DIR, 'runner.js')], {
        env,
        cwd: REPO_ROOT,
        jsonMode: opts.json,
        label: 'node --check tests/phase2-vsix-gate/runner.js',
      })
    );
    checks.push(
      runCommand('cargo', ['test', '-j', '2', '-p', 'rustcode-ext-host', '--test', 'real_vsix_gate', '--no-run'], {
        env,
        cwd: REPO_ROOT,
        jsonMode: opts.json,
        label: 'cargo test --no-run real_vsix_gate',
      })
    );
    checks.push(
      runCommand(
        'cargo',
        ['clippy', '-j', '2', '-p', 'rustcode-ext-host', '--no-deps', '--all-targets', '--', '-D', 'warnings'],
        {
          env,
          cwd: REPO_ROOT,
          jsonMode: opts.json,
          label: 'cargo clippy rustcode-ext-host',
        }
      )
    );
    const ok = checks.every((c) => c.ok);
    if (opts.json) {
      process.stdout.write(`${JSON.stringify({ ok, mode: 'syntax-check', checks }, null, 2)}\n`);
    }
    process.exit(ok ? 0 : 1);
  }

  const extraEnv = {};
  let downloads = [];
  if (opts.live) {
    if (!opts.json) {
      process.stdout.write(`==> Preparing real unmodified .vsix cache in ${catalog.cacheDir}\n`);
    }
    downloads = await ensureCachedVsixPackages(catalog, opts);
    extraEnv.RUSTCODE_LIVE_VSIX = '1';
    if (opts.filter) {
      extraEnv.RUSTCODE_VSIX_FILTER = opts.filter;
    }
  }

  const env = buildEnv(extraEnv);
  checks.push(
    runCommand(process.execPath, ['ext-host-js/test.js'], {
      env,
      cwd: REPO_ROOT,
      jsonMode: opts.json,
      label: 'ext-host-js unit tests',
    })
  );

  checks.push(
    runCommand('cargo', ['test', '-j', '2', '-p', 'rustcode-ext-host', '--test', 'real_vsix_gate'], {
      env,
      cwd: REPO_ROOT,
      jsonMode: opts.json,
      label: 'rust offline real_vsix_gate harness',
    })
  );

  let gateReport = null;
  if (opts.live) {
    checks.push(
      runCommand(
        'cargo',
        [
          'test',
          '-j',
          '2',
          '-p',
          'rustcode-ext-host',
          '--test',
          'real_vsix_gate',
          '--',
          '--ignored',
          '--nocapture',
        ],
        {
          env,
          cwd: REPO_ROOT,
          jsonMode: opts.json,
          label: 'rust LIVE Open VSX real_vsix_gate (10 extensions)',
        }
      )
    );
    const reportPath = path.resolve(REPO_ROOT, catalog.cacheDir, 'gate-report.json');
    if (fs.existsSync(reportPath)) {
      try {
        gateReport = JSON.parse(fs.readFileSync(reportPath, 'utf8'));
      } catch (_) {}
    }
  }

  const ok = checks.every((c) => c.ok);
  if (opts.json) {
    process.stdout.write(
      `${JSON.stringify({ ok, mode: opts.live ? 'live' : 'offline', downloads, checks, gateReport }, null, 2)}\n`
    );
  }
  process.exit(ok ? 0 : 1);
}

main().catch((err) => {
  process.stderr.write(`[phase2-vsix-gate] Fatal error: ${err && err.stack ? err.stack : err}\n`);
  process.exit(1);
});
