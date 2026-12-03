'use strict';
// Every command with a VS Code default key must be bound to one of VS Code's keys in
// RustCode's default keymap, apart from the listed differences. No build needed.
const assert = require('assert');
const fs = require('fs');
const path = require('path');

const root = path.resolve(__dirname, '..', '..', '..');
const fixtures = path.join(__dirname, '..', 'fixtures');
const read = (file) => JSON.parse(fs.readFileSync(file, 'utf8').replace(/^\s*\/\/.*$/gm, ''));
const keymap = (os) => read(path.join(root, 'resources', 'default-keymaps', `${os}.json`));
const normalize = (chord) => chord.toLowerCase().split(' ').map((combo) => {
  const parts = combo.split('+');
  const key = parts.pop();
  return [...parts.sort(), key].join('+');
}).join(' ');

const allowed = read(path.join(fixtures, 'allowed-differences.json'));
for (const os of ['windows', 'linux', 'macos']) {
  // macOS layers its Cmd bindings over the Ctrl keymap.
  const ours = os === 'macos' ? [...keymap('linux'), ...keymap('macos')] : keymap(os);
  const vscode = read(path.join(fixtures, `vscode-keybindings-${os}.json`));
  assert.ok(vscode.length > 50, `${os}: fixture looks truncated`);
  const different = [...new Set(vscode.map((e) => e.command))].filter((command) => {
    const theirs = new Set(vscode.filter((e) => e.command === command).map((e) => normalize(e.key)));
    return !ours.some((e) => e.command === command && theirs.has(normalize(e.key)));
  });
  const unexpected = different.filter((command) => !allowed[os].includes(command));
  assert.deepStrictEqual(unexpected, [], `${os}: keys differ from VS Code`);
  console.log(`ok ${os}: ${vscode.length} VS Code bindings, ${different.length} listed differences`);
}
