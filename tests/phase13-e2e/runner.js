#!/usr/bin/env node
'use strict';
// Phase 13 GUI verification.
//   tier 1  keymap parity with VS Code (Node only)
//   tier 2  window integration: title, decorations, drag and drop, state restore
//   tier 3  text measurement accuracy and screenshots
//   tier 4  frame pacing: idle redraws and scroll frame time
// Tiers 2-4 build the desktop binary and drive it with `--test-driver` (use xvfb-run on a
// headless Linux machine). `--syntax-check` only parses; it never builds.
// Screenshots are compared with goldens/<platform>/ when a golden exists; none are committed
// yet, so new ones are only recorded in output/.
const fs = require('fs');
const os = require('os');
const path = require('path');
const { spawnSync } = require('child_process');
const { difference, readPng } = require('./golden');

const here = __dirname;
const root = path.resolve(here, '..', '..');
const output = path.join(here, 'output');

const opts = { tier: 'all', syntaxCheck: false, json: false, filter: null };
const argv = process.argv.slice(2);
for (let i = 0; i < argv.length; i++) {
  if (argv[i] === '--syntax-check') opts.syntaxCheck = true;
  else if (argv[i] === '--json') opts.json = true;
  else if (argv[i] === '--tier') opts.tier = argv[++i];
  else if (argv[i] === '--filter') opts.filter = argv[++i];
  else {
    console.error(`Unknown argument: ${argv[i]}`);
    process.exit(2);
  }
}
if (!['1', '2', '3', '4', 'all'].includes(opts.tier)) {
  console.error('--tier expects 1, 2, 3, 4 or all');
  process.exit(2);
}

const jsTests = path.join(here, 'js');
// Scripts of one tier run in order against the same workspace and user data.
const driverScripts = {
  2: ['tier2_window.json', 'tier2_restore.json'],
  3: ['tier3_text.json'],
  4: ['tier4_frames.json'],
};

function run(label, command, args, cwd) {
  const result = spawnSync(command, args, {
    cwd,
    encoding: 'utf8',
    stdio: opts.json ? 'pipe' : 'inherit',
    timeout: 45 * 60 * 1000,
  });
  return { label, ok: !result.error && result.status === 0 };
}

function syntaxCheck() {
  const results = [];
  const js = [__filename, path.join(here, 'golden.js'),
    ...fs.readdirSync(jsTests).map((f) => path.join(jsTests, f))];
  for (const file of js) {
    results.push(run(`node --check ${path.basename(file)}`, process.execPath, ['--check', file], root));
  }
  for (const dir of ['scripts', 'fixtures']) {
    for (const name of fs.readdirSync(path.join(here, dir))) {
      let ok = true;
      try {
        JSON.parse(fs.readFileSync(path.join(here, dir, name), 'utf8'));
      } catch (err) {
        ok = false;
        console.error(`${name}: ${err.message}`);
      }
      results.push({ label: `parse ${name}`, ok });
    }
  }
  return results;
}

/** Sample workspace the driver scripts open. */
function createWorkspace(dir) {
  fs.mkdirSync(dir, { recursive: true });
  fs.writeFileSync(path.join(dir, 'main.rs'),
    'fn main() {\n    let answer = 42; // iiiiWWWW\n    println!("{answer}");\n}\n');
  fs.writeFileSync(path.join(dir, 'notes.md'), '漢字 and ASCII → mixed\n');
  fs.writeFileSync(path.join(dir, 'long.rs'),
    Array.from({ length: 2000 }, (_, i) => `fn item_${i}() -> usize { ${i} }`).join('\n') + '\n');
}

function binary() {
  const target = process.env.CARGO_TARGET_DIR || path.join(root, 'target');
  return path.join(target, 'debug', process.platform === 'win32' ? 'rustcode.exe' : 'rustcode');
}

function compareScreenshots(dir) {
  return fs.readdirSync(dir).filter((f) => f.endsWith('.png')).map((name) => {
    const golden = path.join(here, 'goldens', process.platform, name);
    if (!fs.existsSync(golden)) {
      return { label: `screenshot ${name} recorded (no golden)`, ok: true };
    }
    const fraction = difference(readPng(path.join(dir, name)), readPng(golden));
    return {
      label: `screenshot ${name} differs in ${(fraction * 100).toFixed(2)}% of pixels`,
      ok: fraction <= 0.01,
    };
  });
}

function driverTier(tier) {
  const dir = path.join(output, `tier${tier}`);
  fs.rmSync(dir, { recursive: true, force: true });
  const workspace = path.join(dir, 'workspace');
  createWorkspace(workspace);
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode-phase13-'));
  const results = [];
  for (const name of driverScripts[tier]) {
    const script = path.join(dir, name);
    // The custom title bar replaces OS decorations except on macOS.
    const decorated = process.platform === 'darwin';
    fs.writeFileSync(script, fs.readFileSync(path.join(here, 'scripts', name), 'utf8')
      .replace('"__DECORATED__"', String(decorated)));
    results.push(run(`tier ${tier}: ${name}`, binary(), [
      '--gui', '--disable-extensions',
      '--user-data-dir', path.join(temp, 'data'),
      '--extensions-dir', path.join(temp, 'extensions'),
      '--test-driver', script,
      workspace,
    ], workspace));
    const report = script.replace(/\.json$/, '.report.json');
    if (fs.existsSync(report)) {
      for (const step of JSON.parse(fs.readFileSync(report, 'utf8')).steps.filter((s) => !s.ok)) {
        console.error(`step ${step.index} ${JSON.stringify(step.step)}: ${step.message}`);
      }
    }
  }
  fs.rmSync(temp, { recursive: true, force: true });
  return [...results, ...compareScreenshots(dir)];
}

let results = [];
if (opts.syntaxCheck) {
  results = syntaxCheck();
} else {
  const tiers = opts.tier === 'all' ? [1, 2, 3, 4] : [Number(opts.tier)];
  const wanted = tiers.filter((t) => !opts.filter || `tier${t}`.includes(opts.filter)
    || (driverScripts[t] || ['keymap']).some((name) => name.includes(opts.filter)));
  if (wanted.includes(1)) {
    for (const file of fs.readdirSync(jsTests).filter((f) => f.endsWith('.test.js'))) {
      results.push(run(`tier 1: ${file}`, process.execPath, [path.join(jsTests, file)], root));
    }
  }
  const gui = wanted.filter((t) => t > 1);
  if (gui.length > 0) {
    const build = run('build desktop binary', 'cargo',
      ['build', '-j', '2', '-p', 'rustcode-app', '--features', 'desktop', '--bin', 'rustcode'], root);
    results.push(build);
    if (build.ok) results.push(...gui.flatMap(driverTier));
  }
}

const failed = results.filter((r) => !r.ok);
if (opts.json) {
  console.log(JSON.stringify({ ok: failed.length === 0, results }, null, 2));
} else {
  for (const r of results) console.log(`${r.ok ? 'PASS' : 'FAIL'} ${r.label}`);
}
process.exit(failed.length === 0 ? 0 : 1);
