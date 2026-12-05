'use strict';

// Every command with a VS Code default key must be bound to one of VS Code's keys in
// RustCode's default keymap, apart from the listed differences. Conditional VS Code
// bindings carry the same `when` clause, and RustCode publishes every key it relies on.

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');

const { REPO_ROOT } = require('./helpers');

const fixtures = path.join(REPO_ROOT, 'tests', 'gui', 'fixtures');
const read = (file) => JSON.parse(fs.readFileSync(file, 'utf8').replace(/^\s*\/\/.*$/gm, ''));
const keymap = (os) => read(path.join(REPO_ROOT, 'resources', 'default-keymaps', `${os}.json`));
const normalize = (chord) => chord.toLowerCase().split(' ').map((combo) => {
  const parts = combo.split('+');
  const key = parts.pop();
  return [...parts.sort(), key].join('+');
}).join(' ');

// Plain Ctrl+letter bindings also yield to the terminal.
const disjuncts = (when) => [...new Set((when || '').split('||')
  .map((d) => d.trim().replace(/ && !terminalFocus$/, '')))].sort();

const allowed = read(path.join(fixtures, 'allowed-differences.json'));
const whenDifferences = read(path.join(fixtures, 'when-differences.json'));
const workbench = fs.readFileSync(
  path.join(REPO_ROOT, 'crates', 'rustcode-workbench', 'src', 'window.rs'),
  'utf8'
);
// Used by VS Code only as an alternative; RustCode has no such profiles.
const neverPublished = new Set(['terminalWebExtensionContributedProfile']);

describe('default keymap parity with VS Code', () => {
  for (const os of ['windows', 'linux', 'macos']) {
    test(`${os} keybindings match VS Code defaults`, () => {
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
    });

    test(`${os} when clauses match VS Code and reference published context keys`, () => {
      const vscode = read(path.join(fixtures, `vscode-keybindings-${os}.json`));
      let compared = 0;
      for (const entry of keymap(os)) {
        const theirs = vscode.filter((e) => e.command === entry.command
          && normalize(e.key) === normalize(entry.key));
        // Keys that VS Code does not condition may keep RustCode's own guard.
        if (theirs.length > 0 && theirs.every((e) => e.when)
          && !whenDifferences[os][`${entry.key} ${entry.command}`]) {
          assert.deepStrictEqual(
            disjuncts(entry.when),
            disjuncts(theirs.map((e) => e.when).join(' || ')),
            `${os}: when clause of ${entry.key} ${entry.command}`
          );
          compared += 1;
        }
        // A key that is required to be true must be set somewhere, or the binding is dead.
        const clause = (entry.when || '').replace(/'[^']*'/g, '').replace(/![A-Za-z_][\w.:-]*/g, '');
        for (const key of clause.match(/[A-Za-z_][\w.:-]*/g) || []) {
          if (!neverPublished.has(key)) {
            assert.ok(workbench.includes(`"${key}"`), `${os}: ${entry.key} needs unset key ${key}`);
          }
        }
      }
      assert.ok(compared > 20, `${os}: only ${compared} when clauses compared`);
    });
  }
});
