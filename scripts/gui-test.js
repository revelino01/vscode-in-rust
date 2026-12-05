#!/usr/bin/env node
'use strict';
// Live GUI E2E test runner driving `rustcode --test-driver <script.json>`.
//
// Scenario groups:
//   window  window integration (decorations, drag/drop, command palette, sidebar, fullscreen,
//           geometry) followed by `restore.json` against the same workspace and user-data dir
//   text    text measurement accuracy (`assert_caret_matches_glyphs`) and editor/unicode goldens
//   frames  frame pacing (idle redraw count and scroll frame latency)
//
// Golden comparison runs in Rust via `DriverStep::AssertGolden` against
// `tests/goldens/<linux|macos|windows>/<name>.png`.
// On headless Linux (DISPLAY unset), invocations are automatically wrapped with `xvfb-run`
// when available.

const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');

const root = path.resolve(__dirname, '..');
const guiDir = path.join(root, 'tests', 'gui');
const scriptsDir = path.join(guiDir, 'scripts');
const fixturesDir = path.join(guiDir, 'fixtures');
const outputDir = path.join(guiDir, 'output');
const defaultGoldensDir = path.join(root, 'tests', 'goldens');

const scenarioGroups = [
  { name: 'window', scripts: ['window.json', 'restore.json'] },
  { name: 'text', scripts: ['text.json'] },
  { name: 'frames', scripts: ['frames.json'] },
];

function printUsage() {
  console.log(
    [
      'Usage: node scripts/gui-test.js [options]',
      '',
      'Options:',
      '  --syntax-check      Validate script JS syntax and tests/gui/{scripts,fixtures}/*.json without building',
      '  --script <name>     Run a specific scenario group or script (window, restore, text, frames)',
      '  --filter <substr>   Run only scenario groups matching substring',
      '  --no-build          Skip `cargo build` and use existing desktop binary',
      '  --update-goldens    Set RUSTCODE_UPDATE_GOLDENS=1 to write/refresh golden PNG baselines',
      '  --require-goldens   Set RUSTCODE_REQUIRE_GOLDENS=1 to fail if any golden PNG is missing',
      '  --json              Emit machine-readable JSON results to stdout',
      '  -h, --help          Show this help message',
    ].join('\n'),
  );
}

const opts = {
  syntaxCheck: false,
  script: null,
  filter: null,
  json: false,
  noBuild: false,
  updateGoldens: false,
  requireGoldens: false,
};

const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  const arg = argv[i];
  if (arg === '--syntax-check') {
    opts.syntaxCheck = true;
  } else if (arg === '--json') {
    opts.json = true;
  } else if (arg === '--no-build') {
    opts.noBuild = true;
  } else if (arg === '--update-goldens') {
    opts.updateGoldens = true;
  } else if (arg === '--require-goldens') {
    opts.requireGoldens = true;
  } else if (arg === '-h' || arg === '--help') {
    printUsage();
    process.exit(0);
  } else if (arg === '--script' || arg.startsWith('--script=')) {
    const val = arg === '--script' ? argv[++i] : arg.slice('--script='.length);
    if (!val) {
      console.error('--script requires a value');
      process.exit(2);
    }
    opts.script = val;
  } else if (arg === '--filter' || arg.startsWith('--filter=')) {
    const val = arg === '--filter' ? argv[++i] : arg.slice('--filter='.length);
    if (!val) {
      console.error('--filter requires a value');
      process.exit(2);
    }
    opts.filter = val;
  } else {
    console.error(`Unknown argument: ${arg}`);
    process.exit(2);
  }
}

function run(label, command, args, cwd, env = process.env) {
  const result = spawnSync(command, args, {
    cwd,
    env,
    encoding: 'utf8',
    stdio: opts.json ? 'pipe' : 'inherit',
    timeout: 45 * 60 * 1000,
  });
  return {
    label,
    ok: !result.error && result.status === 0,
    ...(result.error ? { error: result.error.message } : {}),
  };
}

let cachedUseXvfb = null;
function shouldUseXvfb() {
  if (cachedUseXvfb !== null) return cachedUseXvfb;
  if (process.platform !== 'linux' || process.env.DISPLAY) {
    cachedUseXvfb = false;
    return false;
  }
  const probe = spawnSync('xvfb-run', ['--help'], { stdio: 'ignore' });
  cachedUseXvfb = !(probe.error && probe.error.code === 'ENOENT');
  return cachedUseXvfb;
}

function syntaxCheck() {
  const results = [];
  results.push(
    run(
      `node --check ${path.relative(root, __filename)}`,
      process.execPath,
      ['--check', __filename],
      root,
    ),
  );

  if (!fs.existsSync(scriptsDir)) {
    results.push({ label: 'tests/gui/scripts directory exists', ok: false });
    return results;
  }

  const scriptFiles = fs
    .readdirSync(scriptsDir)
    .filter((f) => f.endsWith('.json'))
    .sort();
  if (scriptFiles.length === 0) {
    results.push({ label: 'tests/gui/scripts contains JSON scripts', ok: false });
  }
  for (const name of scriptFiles) {
    const filePath = path.join(scriptsDir, name);
    let ok = true;
    try {
      const parsed = JSON.parse(fs.readFileSync(filePath, 'utf8'));
      if (!Array.isArray(parsed)) {
        throw new Error('expected a JSON array of driver steps');
      }
    } catch (err) {
      ok = false;
      if (!opts.json) console.error(`scripts/${name}: ${err.message}`);
    }
    results.push({ label: `parse scripts/${name}`, ok });
  }

  if (fs.existsSync(fixturesDir)) {
    const fixtureFiles = fs
      .readdirSync(fixturesDir)
      .filter((f) => f.endsWith('.json'))
      .sort();
    for (const name of fixtureFiles) {
      const filePath = path.join(fixturesDir, name);
      let ok = true;
      try {
        JSON.parse(fs.readFileSync(filePath, 'utf8'));
      } catch (err) {
        ok = false;
        if (!opts.json) console.error(`fixtures/${name}: ${err.message}`);
      }
      results.push({ label: `parse fixtures/${name}`, ok });
    }
  }

  return results;
}

/** Sample workspace the driver scripts open. */
function createWorkspace(dir) {
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(
    path.join(dir, 'main.rs'),
    'fn main() {\n    let answer = 42; // iiiiWWWW\n    println!("{answer}");\n}\n',
  );
  fs.writeFileSync(path.join(dir, 'notes.md'), '漢字 and ASCII → mixed\n');
  fs.writeFileSync(
    path.join(dir, 'long.rs'),
    Array.from({ length: 2000 }, (_, i) => `fn item_${i}() -> usize { ${i} }`).join('\n') + '\n',
  );
}

function resolveBinary() {
  if (process.env.RUSTCODE_BIN) return process.env.RUSTCODE_BIN;
  const target = process.env.CARGO_TARGET_DIR || path.join(root, 'target');
  return path.join(target, 'debug', process.platform === 'win32' ? 'rustcode.exe' : 'rustcode');
}

function selectGroups() {
  let groups = scenarioGroups;
  if (opts.script) {
    const wanted = opts.script.trim();
    groups = groups.filter(
      (g) =>
        g.name === wanted ||
        g.scripts.some((s) => s === wanted || s.replace(/\.json$/, '') === wanted),
    );
    if (groups.length === 0) {
      const known = scenarioGroups
        .flatMap((g) => [g.name, ...g.scripts])
        .filter((v, i, arr) => arr.indexOf(v) === i)
        .join(', ');
      console.error(`Unknown --script '${opts.script}'. Available: ${known}`);
      process.exit(2);
    }
  }
  if (opts.filter) {
    groups = groups.filter(
      (g) => g.name.includes(opts.filter) || g.scripts.some((s) => s.includes(opts.filter)),
    );
  }
  return groups;
}

function runScenarioGroup(group, binPath) {
  const dir = path.join(outputDir, group.name);
  fs.rmSync(dir, { recursive: true, force: true });
  const workspace = path.join(dir, 'workspace');
  createWorkspace(workspace);

  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode-gui-test-'));
  const results = [];
  const childEnv = {
    ...process.env,
    RUSTCODE_GOLDENS_DIR: process.env.RUSTCODE_GOLDENS_DIR || defaultGoldensDir,
  };
  if (opts.updateGoldens) childEnv.RUSTCODE_UPDATE_GOLDENS = '1';
  if (opts.requireGoldens) childEnv.RUSTCODE_REQUIRE_GOLDENS = '1';

  const useXvfb = shouldUseXvfb();

  try {
    for (const name of group.scripts) {
      const scriptOut = path.join(dir, name);
      // The custom title bar replaces OS decorations except on macOS.
      const decorated = process.platform === 'darwin';
      const template = fs.readFileSync(path.join(scriptsDir, name), 'utf8');
      fs.writeFileSync(scriptOut, template.replace('"__DECORATED__"', String(decorated)));

      const rustcodeArgs = [
        '--gui',
        '--disable-extensions',
        '--user-data-dir',
        path.join(temp, 'data'),
        '--extensions-dir',
        path.join(temp, 'extensions'),
        '--test-driver',
        scriptOut,
        workspace,
      ];
      const command = useXvfb ? 'xvfb-run' : binPath;
      const args = useXvfb
        ? ['-a', '-s', '-screen 0 1920x1080x24', binPath, ...rustcodeArgs]
        : rustcodeArgs;

      const res = run(`${group.name}: ${name}`, command, args, workspace, childEnv);
      const reportPath = scriptOut.replace(/\.json$/, '.report.json');
      if (fs.existsSync(reportPath)) {
        const report = JSON.parse(fs.readFileSync(reportPath, 'utf8'));
        const failures = (report.steps || []).filter((s) => !s.ok);
        if (!report.passed || failures.length > 0) {
          res.ok = false;
          res.failures = failures.map((s) => ({
            index: s.index,
            step: s.step,
            message: s.message,
          }));
          if (!opts.json) {
            for (const step of failures) {
              console.error(`step ${step.index} ${JSON.stringify(step.step)}: ${step.message}`);
            }
          }
        }
      }
      results.push(res);
    }
  } finally {
    fs.rmSync(temp, { recursive: true, force: true });
  }

  return results;
}

let results = [];
if (opts.syntaxCheck) {
  results = syntaxCheck();
} else {
  const groups = selectGroups();
  if (groups.length > 0) {
    const binPath = resolveBinary();
    let ready = true;
    if (!opts.noBuild) {
      const build = run(
        'build desktop binary',
        'cargo',
        ['build', '-j', '2', '-p', 'rustcode-app', '--features', 'desktop', '--bin', 'rustcode'],
        root,
      );
      results.push(build);
      ready = build.ok;
    } else if (!fs.existsSync(binPath)) {
      results.push({
        label: `desktop binary exists (${binPath})`,
        ok: false,
      });
      ready = false;
    }
    if (ready) {
      for (const group of groups) {
        results.push(...runScenarioGroup(group, binPath));
      }
    }
  }
}

const failed = results.filter((r) => !r.ok);
if (opts.json) {
  console.log(JSON.stringify({ ok: failed.length === 0, results }, null, 2));
} else {
  for (const r of results) {
    console.log(`${r.ok ? 'PASS' : 'FAIL'} ${r.label}`);
  }
}
process.exit(failed.length === 0 ? 0 : 1);
