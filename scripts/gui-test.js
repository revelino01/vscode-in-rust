#!/usr/bin/env node
'use strict';
// Live GUI E2E test runner driving `rustcode --test-driver <script.json>`.
//
// Scenario groups:
//   welcome clean launch / welcome view golden baseline
//   window  window integration (decorations, drag/drop, command palette, sidebar, fullscreen,
//           geometry) followed by `restore.json` against the same workspace and user-data dir
//   text    text measurement accuracy (`assert_caret_matches_glyphs`), live text editing, and
//           editor/unicode goldens
//   panel   bottom panel and terminal/output tab golden baselines
//   frames  frame pacing (idle redraw count and 2,000-line scroll latency)
//
// Golden comparison runs exclusively in Rust via `DriverStep::AssertGolden`
// (`rustcode-platform::render::png_diff`) against `tests/goldens/<linux|macos|windows>/<name>.png`
// with <= 0.1% (`0.001`) mismatched pixel ratio tolerance.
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

/** Maximum allowed fraction of mismatched pixels per golden baseline (0.1%). */
const STRICT_GOLDEN_MAX_DIFF = 0.001;
/** Hardware GPU 120 FPS presentation frame pacing budget (ms). */
const STRICT_GPU_FRAME_BUDGET_MS = 8.33;
/**
 * Relaxed scroll frame ceiling (ms) used ONLY when explicitly opted into via
 * `--software-renderer` / `RUSTCODE_SOFTWARE_RENDERER=1` for headless Mesa/llvmpipe
 * or software-GPU CI runners without hardware presentation acceleration.
 */
const SOFTWARE_RENDERER_FRAME_BUDGET_MS = 500;

const scenarioGroups = [
  { name: 'welcome', scripts: ['welcome.json'] },
  { name: 'window', scripts: ['window.json', 'restore.json'] },
  { name: 'text', scripts: ['text.json'] },
  { name: 'panel', scripts: ['panel.json'] },
  { name: 'frames', scripts: ['frames.json'] },
];

function envFlagEnabled(name) {
  const raw = process.env[name];
  if (!raw) return false;
  const v = raw.trim().toLowerCase();
  return v === '1' || v === 'true' || v === 'yes';
}

function canonicalGoldenOs(platform = process.platform) {
  if (platform === 'win32') return 'windows';
  if (platform === 'darwin') return 'macos';
  return platform;
}

function printUsage() {
  console.log(
    [
      'Usage: node scripts/gui-test.js [options]',
      '',
      'Options:',
      '  --syntax-check        Validate script JS syntax, JSON scripts, and <= 0.1% golden bounds',
      '  --script <name>       Run a specific scenario group or script (welcome, window, restore, text, panel, frames)',
      '  --filter <substr>     Run only scenario groups matching substring',
      '  --binary <path>       Use an explicit rustcode desktop binary path (overrides RUSTCODE_BIN)',
      '  --no-build            Skip `cargo build` and use existing desktop binary',
      '  --update-goldens      Set RUSTCODE_UPDATE_GOLDENS=1 to write/refresh tests/goldens/<os>/*.png',
      '  --strict-goldens      Fail if any tests/goldens/<os>/*.png baseline is missing (RUSTCODE_STRICT_GOLDENS=1)',
      '  --require-goldens     Alias for --strict-goldens (RUSTCODE_REQUIRE_GOLDENS=1)',
      '  --strict-frames       Enforce strict < 8.33 ms (120 FPS) GPU scroll frame budget',
      '  --software-renderer   Opt into relaxed 500 ms frame ceiling for headless Mesa/llvmpipe CI only',
      '  --json                Emit machine-readable JSON results to stdout',
      '  -h, --help            Show this help message',
      '',
      'Environment variables:',
      '  RUSTCODE_BIN                 Path to desktop rustcode binary',
      '  RUSTCODE_GOLDENS_DIR         Override root goldens directory (default: tests/goldens)',
      '  RUSTCODE_UPDATE_GOLDENS=1    Write/refresh canonical OS golden PNG baselines',
      '  RUSTCODE_STRICT_GOLDENS=1    Fail on any missing golden baseline (alias: RUSTCODE_REQUIRE_GOLDENS=1)',
      '  RUSTCODE_STRICT_FRAME_BUDGET=1  Enforce 8.33 ms scroll frame budget',
      '  RUSTCODE_SOFTWARE_RENDERER=1    Relax scroll frame budget to 500 ms for headless software GPUs',
      '  RUSTCODE_FRAME_BUDGET_MS=<n>    Explicit positive scroll frame budget override (ms)',
    ].join('\n'),
  );
}

const opts = {
  syntaxCheck: false,
  script: null,
  filter: null,
  binary: null,
  json: false,
  noBuild: false,
  updateGoldens: envFlagEnabled('RUSTCODE_UPDATE_GOLDENS'),
  strictGoldens:
    envFlagEnabled('RUSTCODE_STRICT_GOLDENS') || envFlagEnabled('RUSTCODE_REQUIRE_GOLDENS'),
  explicitUpdateFlag: false,
  explicitStrictFlag: false,
  strictFrames: envFlagEnabled('RUSTCODE_STRICT_FRAME_BUDGET'),
  softwareRenderer: envFlagEnabled('RUSTCODE_SOFTWARE_RENDERER'),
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
    opts.explicitUpdateFlag = true;
  } else if (arg === '--strict-goldens' || arg === '--require-goldens') {
    opts.strictGoldens = true;
    opts.explicitStrictFlag = true;
  } else if (arg === '--strict-frames') {
    opts.strictFrames = true;
  } else if (arg === '--software-renderer') {
    opts.softwareRenderer = true;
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
  } else if (arg === '--binary' || arg.startsWith('--binary=')) {
    const val = arg === '--binary' ? argv[++i] : arg.slice('--binary='.length);
    if (!val) {
      console.error('--binary requires a value');
      process.exit(2);
    }
    opts.binary = val;
  } else {
    console.error(`Unknown argument: ${arg}`);
    process.exit(2);
  }
}

if (opts.explicitUpdateFlag && opts.explicitStrictFlag) {
  console.error('Cannot combine --update-goldens with --strict-goldens/--require-goldens');
  process.exit(2);
}
if (opts.updateGoldens) {
  // Refreshing baselines explicitly writes missing goldens rather than failing on absence.
  opts.strictGoldens = false;
}
if (opts.strictFrames && opts.softwareRenderer) {
  console.error('Cannot combine --strict-frames with --software-renderer');
  process.exit(2);
}

function resolveFrameBudget() {
  const rawOverride = process.env.RUSTCODE_FRAME_BUDGET_MS;
  if (rawOverride && rawOverride.trim() !== '') {
    const parsed = Number(rawOverride.trim());
    if (!Number.isFinite(parsed) || parsed <= 0) {
      console.error(
        `Invalid RUSTCODE_FRAME_BUDGET_MS='${rawOverride}' (expected a positive finite number)`,
      );
      process.exit(2);
    }
    return { budgetMs: parsed, mode: 'env-override' };
  }
  if (opts.softwareRenderer) {
    return {
      budgetMs: SOFTWARE_RENDERER_FRAME_BUDGET_MS,
      mode: 'software-renderer-relaxed',
    };
  }
  return {
    budgetMs: STRICT_GPU_FRAME_BUDGET_MS,
    mode: 'strict-gpu-120fps',
  };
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

  const registered = new Set(scenarioGroups.flatMap((g) => g.scripts));
  const goldenNames = new Set();

  for (const name of scriptFiles) {
    const filePath = path.join(scriptsDir, name);
    let ok = true;
    try {
      const parsed = JSON.parse(fs.readFileSync(filePath, 'utf8'));
      if (!Array.isArray(parsed)) {
        throw new Error('expected a JSON array of driver steps');
      }
      if (!registered.has(name)) {
        throw new Error('script is not registered in scenarioGroups');
      }
      for (let i = 0; i < parsed.length; i++) {
        const step = parsed[i];
        if (!step || typeof step !== 'object' || Array.isArray(step)) {
          throw new Error(`step ${i}: expected single-key object`);
        }
        if (step.assert_golden !== undefined) {
          const g = step.assert_golden;
          if (!g || typeof g.name !== 'string' || g.name.trim() === '') {
            throw new Error(`step ${i}: assert_golden requires non-empty string name`);
          }
          if (goldenNames.has(g.name)) {
            throw new Error(`step ${i}: duplicate golden name '${g.name}'`);
          }
          goldenNames.add(g.name);
          if (g.max_diff_fraction !== undefined) {
            if (
              typeof g.max_diff_fraction !== 'number' ||
              !Number.isFinite(g.max_diff_fraction) ||
              g.max_diff_fraction < 0 ||
              g.max_diff_fraction > STRICT_GOLDEN_MAX_DIFF
            ) {
              throw new Error(
                `step ${i}: assert_golden '${g.name}' max_diff_fraction=${g.max_diff_fraction} exceeds strict <= ${STRICT_GOLDEN_MAX_DIFF} (0.1%) tolerance`,
              );
            }
          }
        }
      }
    } catch (err) {
      ok = false;
      if (!opts.json) console.error(`scripts/${name}: ${err.message}`);
    }
    results.push({ label: `parse scripts/${name}`, ok });
  }

  for (const name of registered) {
    if (!scriptFiles.includes(name)) {
      results.push({ label: `registered script scripts/${name} exists`, ok: false });
    }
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
  if (opts.binary) return path.resolve(opts.binary);
  if (process.env.RUSTCODE_BIN) return path.resolve(process.env.RUSTCODE_BIN);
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

function renderTemplate(template, decorated, frameBudgetMs) {
  return template
    .replaceAll('"__DECORATED__"', String(decorated))
    .replaceAll('"__SCROLL_FRAME_BUDGET_MS__"', String(frameBudgetMs));
}

function runScenarioGroup(group, binPath, goldensRoot, frameBudget) {
  const dir = path.join(outputDir, group.name);
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(dir, { recursive: true });

  const goldenOs = canonicalGoldenOs();
  const osGoldensDir = path.join(goldensRoot, goldenOs);
  if (opts.updateGoldens) {
    fs.mkdirSync(osGoldensDir, { recursive: true });
  }

  // Isolate the sample workspace outside the repository tree so git status/branch
  // indicators in the status bar and SCM badge cannot leak into golden PNGs.
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode-gui-test-'));
  const workspace = path.join(temp, 'workspace');
  createWorkspace(workspace);
  const results = [];
  const childEnv = {
    ...process.env,
    RUSTCODE_GOLDENS_DIR: goldensRoot,
    GIT_CEILING_DIRECTORIES: temp,
  };
  if (opts.updateGoldens) {
    childEnv.RUSTCODE_UPDATE_GOLDENS = '1';
    delete childEnv.RUSTCODE_REQUIRE_GOLDENS;
    delete childEnv.RUSTCODE_STRICT_GOLDENS;
  } else {
    delete childEnv.RUSTCODE_UPDATE_GOLDENS;
    if (opts.strictGoldens) {
      // `desktop.rs` checks `RUSTCODE_REQUIRE_GOLDENS`; forward strict alias seamlessly.
      childEnv.RUSTCODE_REQUIRE_GOLDENS = '1';
      childEnv.RUSTCODE_STRICT_GOLDENS = '1';
    }
  }

  const useXvfb = shouldUseXvfb();

  try {
    for (const name of group.scripts) {
      const scriptOut = path.join(dir, name);
      // The custom title bar replaces OS decorations except on macOS.
      const decorated = process.platform === 'darwin';
      const template = fs.readFileSync(path.join(scriptsDir, name), 'utf8');
      fs.writeFileSync(scriptOut, renderTemplate(template, decorated, frameBudget.budgetMs));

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
        const steps = report.steps || [];
        const goldens = steps
          .filter((s) => s.step && typeof s.step === 'object' && 'assert_golden' in s.step)
          .map((s) => ({
            name: s.step.assert_golden.name,
            maxDiffFraction: s.step.assert_golden.max_diff_fraction,
            ok: s.ok,
            message: s.message,
          }));
        const frameChecks = steps
          .filter((s) => s.step && typeof s.step === 'object' && 'assert_max_frame_ms' in s.step)
          .map((s) => ({
            limitMs: s.step.assert_max_frame_ms,
            ok: s.ok,
            message: s.message,
          }));
        if (goldens.length > 0) res.goldens = goldens;
        if (frameChecks.length > 0) res.frameChecks = frameChecks;

        if (!opts.json) {
          for (const g of goldens) {
            console.log(`  golden [${g.name}]: ${g.ok ? 'OK' : 'FAIL'} — ${g.message}`);
          }
          for (const f of frameChecks) {
            console.log(`  frame [<= ${f.limitMs} ms]: ${f.ok ? 'OK' : 'FAIL'} — ${f.message}`);
          }
        }

        const failures = steps.filter((s) => !s.ok);
        if (!report.passed || failures.length > 0) {
          res.ok = false;
          res.failures = failures.map((s) => ({
            index: s.index,
            step: s.step,
            message: s.message,
          }));
          if (!opts.json) {
            let sawMissingGolden = false;
            for (const step of failures) {
              console.error(`step ${step.index} ${JSON.stringify(step.step)}: ${step.message}`);
              if (typeof step.message === 'string' && step.message.includes('Missing required golden baseline')) {
                sawMissingGolden = true;
              }
            }
            if (sawMissingGolden) {
              console.error(
                `Hint: capture live-swapchain baselines for '${goldenOs}' into ${osGoldensDir} with: node scripts/gui-test.js --update-goldens`,
              );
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

const goldensRoot = process.env.RUSTCODE_GOLDENS_DIR || defaultGoldensDir;
const goldenOs = canonicalGoldenOs();
const frameBudget = resolveFrameBudget();

let results = [];
if (opts.syntaxCheck) {
  results = syntaxCheck();
} else {
  if (!opts.json) {
    console.log(
      `GUI driver config: os=${goldenOs}, goldens=${path.join(goldensRoot, goldenOs)}, ` +
        `updateGoldens=${opts.updateGoldens}, strictGoldens=${opts.strictGoldens}, ` +
        `maxGoldenDiff=${(STRICT_GOLDEN_MAX_DIFF * 100).toFixed(1)}%, ` +
        `scrollFrameBudget=${frameBudget.budgetMs}ms (${frameBudget.mode})`,
    );
    if (frameBudget.mode === 'software-renderer-relaxed') {
      console.log(
        `Note: RUSTCODE_SOFTWARE_RENDERER=1 relaxed scroll frame budget to ${frameBudget.budgetMs} ms ` +
          `(strict hardware GPU target is ${STRICT_GPU_FRAME_BUDGET_MS} ms / 120 FPS).`,
      );
    }
  }
  const groups = selectGroups();
  if (groups.length > 0) {
    const binPath = resolveBinary();
    let ready = true;
    const skipBuild = opts.noBuild || Boolean(opts.binary);
    if (!skipBuild) {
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
        results.push(...runScenarioGroup(group, binPath, goldensRoot, frameBudget));
      }
    }
  }
}

const failed = results.filter((r) => !r.ok);
if (opts.json) {
  console.log(
    JSON.stringify(
      {
        ok: failed.length === 0,
        os: goldenOs,
        goldensDir: path.join(goldensRoot, goldenOs),
        maxGoldenDiffFraction: STRICT_GOLDEN_MAX_DIFF,
        updateGoldens: opts.updateGoldens,
        strictGoldens: opts.strictGoldens,
        frameBudgetMs: frameBudget.budgetMs,
        frameBudgetMode: frameBudget.mode,
        results,
      },
      null,
      2,
    ),
  );
} else {
  for (const r of results) {
    console.log(`${r.ok ? 'PASS' : 'FAIL'} ${r.label}`);
  }
}
process.exit(failed.length === 0 ? 0 : 1);
