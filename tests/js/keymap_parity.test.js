'use strict';

// Every command with a VS Code default key must be bound to one of VS Code's keys in
// RustCode's default keymap, apart from explicitly categorized, justified exceptions in
// `allowed-differences.json` (zero stale or uncategorized exemptions permitted).
// Conditional VS Code bindings carry the same `when` clause (zero stale `when-differences.json`
// entries permitted), and RustCode publishes every positive context key it relies on.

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

const positiveContextKeys = (when) => {
  const clause = (when || '')
    .replace(/'[^']*'/g, '')
    .replace(/\/[^/]*\//g, '')
    .replace(/![A-Za-z_][\w.:-]*/g, '');
  return [...new Set(clause.match(/[A-Za-z_][\w.:-]*/g) || [])];
};

const VALID_ALLOWED_CATEGORIES = new Set([
  'out-of-scope',
  'unpublished-context-key',
  'vscode-never-match',
]);

const allowed = read(path.join(fixtures, 'allowed-differences.json'));
const whenDifferences = read(path.join(fixtures, 'when-differences.json'));
const windowDir = path.join(REPO_ROOT, 'crates', 'rustcode-workbench', 'src', 'window');
const stripRustTests = (src) => src.split(/^\s*#\[cfg\(test\)\]\s*\r?\n\s*mod\s+tests\b/m)[0];
const workbench = [
  path.join(REPO_ROOT, 'crates', 'rustcode-workbench', 'src', 'window.rs'),
  ...fs.readdirSync(windowDir)
    .filter((name) => name.endsWith('.rs'))
    .sort()
    .map((name) => path.join(windowDir, name)),
].map((file) => stripRustTests(fs.readFileSync(file, 'utf8'))).join('\n');
// Used by VS Code only as an alternative; RustCode has no such profiles.
const neverPublished = new Set(['terminalWebExtensionContributedProfile']);

describe('default keymap parity with VS Code', () => {
  for (const os of ['windows', 'linux', 'macos']) {
    test(`${os} keybindings match VS Code defaults (100% in-scope, zero stale exceptions)`, () => {
      // macOS layers its Cmd bindings (and explicit `-command` unbindings) over the Linux keymap.
      const ours = os === 'macos' ? [...keymap('linux'), ...keymap('macos')] : keymap(os);
      const vscode = read(path.join(fixtures, `vscode-keybindings-${os}.json`));
      assert.ok(vscode.length > 50, `${os}: fixture looks truncated`);

      const osAllowed = allowed[os];
      assert.ok(
        osAllowed && typeof osAllowed === 'object' && !Array.isArray(osAllowed),
        `${os}: allowed-differences must map command -> { category, reason }`,
      );

      for (const [cmd, meta] of Object.entries(osAllowed)) {
        assert.ok(
          meta && typeof meta === 'object' && VALID_ALLOWED_CATEGORIES.has(meta.category),
          `${os}: allowed-differences['${cmd}'] has invalid category '${meta && meta.category}'`,
        );
        assert.ok(
          typeof meta.reason === 'string' && meta.reason.trim().length > 10,
          `${os}: allowed-differences['${cmd}'] requires a non-empty rationale`,
        );
      }

      const different = [...new Set(vscode.map((e) => e.command))].filter((command) => {
        const theirs = new Set(vscode.filter((e) => e.command === command).map((e) => normalize(e.key)));
        return !ours.some((e) => e.command === command && theirs.has(normalize(e.key)));
      });
      const differentSet = new Set(different);

      const unexpected = different.filter((command) => !(command in osAllowed));
      assert.deepStrictEqual(unexpected, [], `${os}: in-scope keys differ from VS Code`);

      const stale = Object.keys(osAllowed).filter((command) => !differentSet.has(command));
      assert.deepStrictEqual(stale, [], `${os}: stale entries in allowed-differences.json`);

      // Verify categorized exceptions still reflect real runtime/fixture facts.
      for (const [cmd, meta] of Object.entries(osAllowed)) {
        const entries = vscode.filter((e) => e.command === cmd);
        assert.ok(entries.length > 0, `${os}: allowed-differences['${cmd}'] missing from fixture`);
        if (meta.category === 'vscode-never-match') {
          assert.ok(
            entries.every((e) => (e.when || '').includes('neverMatch')),
            `${os}: '${cmd}' marked vscode-never-match but VS Code binding lacks neverMatch`,
          );
        } else if (meta.category === 'unpublished-context-key') {
          const allUnpublished = entries.every((e) =>
            positiveContextKeys(e.when).some(
              (k) => !neverPublished.has(k) && !workbench.includes(`"${k}"`),
            ),
          );
          assert.ok(
            allUnpublished,
            `${os}: '${cmd}' marked unpublished-context-key but all context keys are now published in window.rs — add the default binding!`,
          );
        }
      }
    });

    test(`${os} when clauses match VS Code (zero stale exceptions) and reference published context keys`, () => {
      const vscode = read(path.join(fixtures, `vscode-keybindings-${os}.json`));
      const osWhenDiff = whenDifferences[os] || {};
      const matchedWhenDiffKeys = new Set();
      let compared = 0;

      for (const entry of keymap(os)) {
        if (entry.command.startsWith('-')) {
          continue;
        }
        const theirs = vscode.filter((e) => e.command === entry.command
          && normalize(e.key) === normalize(entry.key));
        const diffKey = `${entry.key} ${entry.command}`;
        // Keys that VS Code does not condition may keep RustCode's own guard.
        if (theirs.length > 0 && theirs.every((e) => e.when)) {
          const oursDisj = disjuncts(entry.when);
          const theirsDisj = disjuncts(theirs.map((e) => e.when).join(' || '));
          const same = JSON.stringify(oursDisj) === JSON.stringify(theirsDisj);
          if (osWhenDiff[diffKey]) {
            assert.ok(
              typeof osWhenDiff[diffKey] === 'string' && osWhenDiff[diffKey].trim().length > 10,
              `${os}: when-differences['${diffKey}'] requires a non-empty rationale`,
            );
            assert.ok(
              !same,
              `${os}: stale when-differences entry '${diffKey}' now matches VS Code`,
            );
            matchedWhenDiffKeys.add(diffKey);
          } else {
            assert.deepStrictEqual(
              oursDisj,
              theirsDisj,
              `${os}: when clause of ${diffKey}`,
            );
            compared += 1;
          }
        }
        // A key that is required to be true must be set somewhere, or the binding is dead.
        for (const key of positiveContextKeys(entry.when)) {
          if (!neverPublished.has(key)) {
            assert.ok(workbench.includes(`"${key}"`), `${os}: ${entry.key} needs unset key ${key}`);
          }
        }
      }

      const staleWhen = Object.keys(osWhenDiff).filter((k) => !matchedWhenDiffKeys.has(k));
      assert.deepStrictEqual(staleWhen, [], `${os}: unused entries in when-differences.json`);
      assert.ok(compared > 20, `${os}: only ${compared} when clauses compared`);
    });
  }

  test('macos -command unbindings target existing linux base bindings', () => {
    const linux = keymap('linux');
    for (const entry of keymap('macos')) {
      if (!entry.command.startsWith('-')) continue;
      const targetCmd = entry.command.slice(1);
      const targetKey = normalize(entry.key);
      const found = linux.some(
        (b) => b.command === targetCmd && normalize(b.key) === targetKey,
      );
      assert.ok(
        found,
        `macos removal '${entry.key} ${entry.command}' does not match any entry in linux.json`,
      );
    }
  });
});
