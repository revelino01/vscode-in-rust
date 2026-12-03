#!/usr/bin/env node
// Complete RustCode's default keymaps from a dump of VS Code's default keybindings.
//
// Usage: node scripts/generate-keymaps.js <dump-dir>
//
// <dump-dir> holds {windows,linux,macos}.keybindings.json as published by
// https://github.com/codebling/vs-code-default-keybindings (VS Code 1.148 at the time of
// writing). Bindings RustCode already ships are kept as they are. For every command that
// RustCode registers and has no binding for yet, VS Code's keys are added, unless the key is
// already taken. VS Code `when` clauses use context keys RustCode does not publish, so editor
// commands get `editorTextFocus` instead.
//
// Writes resources/default-keymaps/<os>.json and, for the parity tests, VS Code's keys of the
// same commands to tests/phase13-e2e/fixtures/vscode-keybindings-<os>.json.
'use strict';
const fs = require('fs');
const path = require('path');

const repo = path.resolve(__dirname, '..');
const dumpDir = process.argv[2];
if (!dumpDir) {
  console.error('usage: node scripts/generate-keymaps.js <dump-dir>');
  process.exit(2);
}

const NAMED_KEYS = new Set([
  'enter', 'escape', 'backspace', 'tab', 'space', 'delete', 'up', 'down', 'left', 'right',
  'home', 'end', 'pageup', 'pagedown',
  ...Array.from({ length: 12 }, (_, i) => `f${i + 1}`),
]);
const MODIFIERS = new Set(['ctrl', 'shift', 'alt', 'cmd', 'meta', 'win']);

/** Strip comments and trailing commas outside strings, then parse. */
function parseJsonc(text) {
  let out = '';
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === '"') {
      let j = i + 1;
      while (j < text.length && text[j] !== '"') j += text[j] === '\\' ? 2 : 1;
      out += text.slice(i, j + 1);
      i = j;
    } else if (c === '/' && text[i + 1] === '/') {
      while (i < text.length && text[i] !== '\n') i++;
      out += '\n';
    } else if (c === '/' && text[i + 1] === '*') {
      i = text.indexOf('*/', i + 2) + 1;
    } else {
      out += c;
    }
  }
  return JSON.parse(out.replace(/,(\s*[}\]])/g, '$1'));
}

/** Command ids registered by the application (`crates/rustcode-app/src/lib.rs`). */
function registeredCommands() {
  const source = fs.readFileSync(path.join(repo, 'crates', 'rustcode-app', 'src', 'lib.rs'), 'utf8');
  const production = source.split(/#\[cfg\(test\)\]\s*\r?\nmod /)[0];
  const ids = new Set(['cursorUndo']);
  for (const m of production.matchAll(/"([a-z][\w-]*(?:\.[\w-]+)+)"/g)) ids.add(m[1]);
  return ids;
}

function isTypable(chord) {
  const combos = chord.split(' ');
  return combos.length <= 2 && combos.every((combo) => {
    const parts = combo.endsWith('++') ? [...combo.slice(0, -2).split('+'), '+'] : combo.split('+');
    const key = parts.pop();
    return parts.every((m) => MODIFIERS.has(m)) && (key.length === 1 || NAMED_KEYS.has(key));
  });
}

// VS Code binds these only in contexts RustCode cannot express; a global binding would
// swallow ordinary editor keys.
const SKIPPED_COMMANDS = new Set([
  'workbench.action.terminal.focus', 'mergeEditor.acceptMerge', 'notebook.cell.execute',
]);

const render = (list) => '[\n' + list.map((e) => '  ' + JSON.stringify(e)).join(',\n') + '\n]\n';
const keymapDir = path.join(repo, 'resources', 'default-keymaps');
const fixtureDir = path.join(repo, 'tests', 'phase13-e2e', 'fixtures');
fs.mkdirSync(fixtureDir, { recursive: true });
const registered = registeredCommands();
const read = (os) => {
  const file = path.join(keymapDir, `${os}.json`);
  return fs.existsSync(file) ? parseJsonc(fs.readFileSync(file, 'utf8')) : null;
};
// Windows shares the Ctrl keymap Linux started from.
const bases = { linux: read('linux'), macos: read('macos'), windows: read('windows') || read('linux') };

for (const os of ['windows', 'linux', 'macos']) {
  const dump = parseJsonc(fs.readFileSync(path.join(dumpDir, `${os}.keybindings.json`), 'utf8'));
  const kept = [...bases[os]];
  const boundCommands = new Set(kept.map((e) => e.command));
  const takenKeys = new Set(kept.map((e) => e.key.toLowerCase()));
  const added = [];
  const parity = [];
  for (const { key, command } of dump) {
    if (!registered.has(command) || !isTypable(key)) continue;
    // A chord starting with Escape would delay every Escape press.
    if (key.startsWith('escape ')) continue;
    if (!parity.some((e) => e.key === key && e.command === command)) parity.push({ key, command });
    if (SKIPPED_COMMANDS.has(command) || boundCommands.has(command) || takenKeys.has(key)) continue;
    if (added.some((e) => e.key === key)) continue;
    const entry = { key, command };
    if (command.startsWith('editor.') || command === 'cursorUndo') entry.when = 'editorTextFocus';
    // Plain Ctrl+letter keys belong to the shell while the terminal has focus.
    else if (/^ctrl\+[a-z]$/.test(key)) entry.when = '!terminalFocus';
    added.push(entry);
  }
  fs.writeFileSync(path.join(keymapDir, `${os}.json`), render([...kept, ...added]));
  fs.writeFileSync(path.join(fixtureDir, `vscode-keybindings-${os}.json`), render(parity));
  console.log(`${os}: ${kept.length} kept, ${added.length} added, ${parity.length} VS Code bindings in fixture`);
  console.log('  added: ' + added.map((e) => `${e.key}=${e.command}`).join(', '));
}
