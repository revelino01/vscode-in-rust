'use strict';

// Phase 11 JS API checks: vscode.env.remoteName, vscode.l10n, and the Tasks API
// shapes that tasks.json-based extensions rely on.

const assert = require('assert');
const fs = require('fs');
const os = require('os');
const path = require('path');

const apiIndex = path.resolve(__dirname, '../../../ext-host-js/vscode-api/index');
const filterArgIdx = process.argv.indexOf('--filter');
const filter = filterArgIdx >= 0 ? process.argv[filterArgIdx + 1] : null;

function section(name, fn) {
  if (filter && !name.includes(filter)) {
    return;
  }
  console.log(`[Phase 11 JS E2E] ${name}...`);
  fn();
}

function freshVscode(env) {
  const saved = {};
  for (const [k, v] of Object.entries(env)) {
    saved[k] = process.env[k];
    if (v === undefined) {
      delete process.env[k];
    } else {
      process.env[k] = v;
    }
  }
  for (const key of Object.keys(require.cache)) {
    if (key.includes(`${path.sep}vscode-api${path.sep}`)) {
      delete require.cache[key];
    }
  }
  const vscode = require(apiIndex);
  for (const [k, v] of Object.entries(saved)) {
    if (v === undefined) {
      delete process.env[k];
    } else {
      process.env[k] = v;
    }
  }
  return vscode;
}

section('env.remoteName local vs remote', () => {
  const local = freshVscode({ RUSTCODE_REMOTE_NAME: undefined });
  assert.strictEqual(local.env.remoteName, undefined);
  const remote = freshVscode({ RUSTCODE_REMOTE_NAME: 'ssh-remote' });
  assert.strictEqual(remote.env.remoteName, 'ssh-remote');
  remote.env._hydrate({ remoteName: 'dev-container' });
  assert.strictEqual(remote.env.remoteName, 'dev-container');
  remote.env._hydrate({ remoteName: '' });
  assert.strictEqual(remote.env.remoteName, undefined);
});

section('l10n.t with bundles, positional and named args', () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'p11-l10n-'));
  const bundlePath = path.join(dir, 'bundle.l10n.de.json');
  fs.writeFileSync(
    bundlePath,
    JSON.stringify({
      'Hello {0}': 'Hallo {0}',
      'Open {file}': 'Öffne {file}',
      'Save/verb': { message: 'Speichern' },
    })
  );
  const vscode = freshVscode({ RUSTCODE_L10N_BUNDLE: bundlePath });
  assert.strictEqual(vscode.l10n.t('Hello {0}', 'Welt'), 'Hallo Welt');
  assert.strictEqual(vscode.l10n.t('Open {file}', { file: 'a.rs' }), 'Öffne a.rs');
  assert.strictEqual(vscode.l10n.t({ message: 'Save', comment: 'verb' }), 'Speichern');
  assert.strictEqual(vscode.l10n.t('Untranslated {0}', 1), 'Untranslated 1');
  assert.strictEqual(vscode.l10n.t('Keep {9}', 'x'), 'Keep {9}');
  assert.ok(vscode.l10n.bundle && vscode.l10n.uri.fsPath.endsWith('bundle.l10n.de.json'));
  vscode.l10n._setBundle(undefined);
  assert.strictEqual(vscode.l10n.t('Hello {0}', 'World'), 'Hello World');
  fs.rmSync(dir, { recursive: true, force: true });
});

section('Tasks API shapes used by tasks.json providers', () => {
  const vscode = freshVscode({});
  const exec = new vscode.ShellExecution('cargo build', { cwd: '/w' });
  assert.strictEqual(exec.commandLine, 'cargo build');
  const task = new vscode.Task(
    { type: 'shell', task: 'build' },
    vscode.TaskScope.Workspace,
    'build',
    'rustcode',
    exec,
    ['$rustc']
  );
  task.group = vscode.TaskGroup.Build;
  assert.strictEqual(task.name, 'build');
  assert.deepStrictEqual(task.problemMatchers, ['$rustc']);
  assert.strictEqual(task.group, vscode.TaskGroup.Build);
  const proc = new vscode.ProcessExecution('node', ['-v']);
  assert.deepStrictEqual(proc.args, ['-v']);
});

console.log('[Phase 11 JS E2E] all checks passed');
