#!/usr/bin/env node
// Complete RustCode's default keymaps from a dump of VS Code's default keybindings.
//
// Usage: node scripts/generate-keymaps.js <dump-dir>
//
// <dump-dir> holds {windows,linux,macos}.keybindings.json as published by
// https://github.com/codebling/vs-code-default-keybindings (VS Code 1.148 at the time of
// writing). Bindings RustCode already ships are kept as they are. For every command that
// RustCode registers and has no binding for yet, VS Code's keys are added, unless the key is
// already taken. Bindings then take VS Code's `when` clause when RustCode publishes every
// context key in it; the others are listed in fixtures/when-differences.json.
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
  ...Array.from({ length: 10 }, (_, i) => `numpad${i}`),
  'numpad_add', 'numpad_subtract', 'numpad_multiply', 'numpad_divide', 'numpad_decimal',
]);
const MODIFIERS = new Set(['ctrl', 'control', 'shift', 'alt', 'opt', 'option', 'cmd', 'command', 'meta', 'win']);
const MODIFIER_ALIASES = {
  control: 'ctrl',
  opt: 'alt',
  option: 'alt',
  command: 'cmd',
  meta: 'cmd',
  win: 'cmd',
};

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

// Context keys VS Code's clauses read that RustCode publishes
// (`sync_when_context_keys`), and those that are never true here, so leaving them unset
// gives the same result.
const PUBLISHED_KEYS = [
  'editorTextFocus', 'editorFocus', 'textInputFocus', 'terminalFocus', 'sideBarFocus',
  'panelFocus', 'inCommandPalette', 'notebookEditorFocused', 'isWorkspaceTrusted',
  'editorIsOpen', 'suggestWidgetVisible', 'foldingEnabled',
  'editorHasCompletionItemProvider', 'editorHasDefinitionProvider',
  'editorHasImplementationProvider', 'editorHasRenameProvider',
  'editorHasDocumentFormattingProvider', 'editorHasCodeActionsProvider',
  'editorHasSignatureHelpProvider', 'canNavigateBack', 'canNavigateForward',
  'activeEditorGroupEmpty', 'inDebugMode', 'debugState', 'debuggersAvailable',
  'taskCommandsRegistered', 'terminalProcessSupported', 'workbench.scm.active',
  'viewContainer.workbench.view.explorer.enabled',
  'viewContainer.workbench.view.extensions.enabled',
  'viewContainer.workbench.view.debug.enabled', 'workbench.panel.output.active',
  'workbench.view.search.active',
];
const NEVER_TRUE_KEYS = [
  'editorReadonly', 'accessibilityHelpIsShown', 'accessibleViewIsShown', 'isSessionsWindow',
  'isAuxiliaryWindowFocusedContext', 'isIOS', 'inCompositeEditor', 'focusedSessionIsAttach',
  'terminalWebExtensionContributedProfile', 'layoutMode',
];
const KNOWN_KEYS = new Set([...PUBLISHED_KEYS, ...NEVER_TRUE_KEYS]);
const FOCUS = /(?<![!\w.])(editorTextFocus|editorFocus|textInputFocus|terminalFocus)\b|!terminalFocus/;

/** Context keys a clause reads (quoted values are not keys). */
const identifiers = (when) => when.replace(/'[^']*'/g, '').match(/[A-Za-z_][\w.:-]*/g) || [];

/** Canonicalize modifier order and aliases across single-key and two-key chords (handles `ctrl++`). */
const normalize = (chord) => chord.toLowerCase().trim().split(/\s+/).map((combo) => {
  if (combo === '+') return '+';
  let key;
  let mods;
  if (combo.endsWith('++')) {
    key = '+';
    mods = combo.slice(0, -2).split('+').filter(Boolean);
  } else {
    const parts = combo.split('+');
    key = parts.pop();
    mods = parts.filter(Boolean);
  }
  const canonicalMods = [...new Set(mods.map((m) => MODIFIER_ALIASES[m] || m))].sort();
  return [...canonicalMods, key].join('+');
}).join(' ');

/**
 * Give `entry` VS Code's `when` clause. Returns why it could not, or null.
 * Plain Ctrl+letter keys also yield to the terminal, as VS Code's shell skip list does.
 */
function carryWhen(entry, entries, dump) {
  // VS Code splits open (`workbench.panel.output`) and close (`toggleOutput` when active);
  // RustCode uses `toggleOutput` for both opening and closing, so never make it close-only.
  if (entry.command === 'workbench.action.output.toggleOutput') {
    delete entry.when;
    return 'toggleOutput opens and closes Output without a separate focus binding';
  }
  const theirs = dump.filter((d) => d.command === entry.command
    && normalize(d.key) === normalize(entry.key));
  if (theirs.length === 0 || theirs.some((d) => !d.when)) return null;
  const disjuncts = [...new Set(theirs.flatMap((d) => d.when.split('||').map((p) => p.trim())))];
  const missing = [...new Set(disjuncts.flatMap(identifiers))].filter((k) => !KNOWN_KEYS.has(k));
  if (missing.length > 0) return `RustCode does not publish ${missing.join(', ')}`;
  if (disjuncts.some((d) => d.includes('('))) return 'parenthesised clause';
  if (entries.some((e) => e.command !== entry.command && normalize(e.key) === normalize(entry.key))) {
    return 'key shared with another RustCode binding';
  }
  const ctrlLetter = /^ctrl\+[a-z]$/.test(normalize(entry.key));
  entry.when = disjuncts
    .map((d) => (ctrlLetter && !FOCUS.test(d) ? `${d} && !terminalFocus` : d))
    .join(' || ');
  return null;
}

// VS Code binds these only in contexts RustCode cannot express; a global binding would
// swallow ordinary editor keys.
const SKIPPED_COMMANDS = new Set([
  'workbench.action.terminal.focus', 'mergeEditor.acceptMerge', 'notebook.cell.execute',
  'search.action.openInEditor',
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
const whenDifferences = {};

for (const os of ['windows', 'linux', 'macos']) {
  const dump = parseJsonc(fs.readFileSync(path.join(dumpDir, `${os}.keybindings.json`), 'utf8'));
  const kept = [...bases[os]];
  const boundCommands = new Set(kept.map((e) => e.command));
  const takenKeys = new Set(kept.map((e) => normalize(e.key)));
  const added = [];
  const parity = [];
  for (const { key, command } of dump) {
    if (!registered.has(command) || !isTypable(key)) continue;
    // A chord starting with Escape would delay every Escape press.
    if (key.startsWith('escape ')) continue;
    const normKey = normalize(key);
    if (!parity.some((e) => normalize(e.key) === normKey && e.command === command)) {
      const clauses = dump.filter((d) => normalize(d.key) === normKey && d.command === command)
        .map((d) => d.when);
      const when = clauses.every(Boolean) ? [...new Set(clauses)].join(' || ') : undefined;
      parity.push(when ? { key, command, when } : { key, command });
    }
    if (SKIPPED_COMMANDS.has(command) || boundCommands.has(command) || takenKeys.has(normKey)) continue;
    if (added.some((e) => normalize(e.key) === normKey)) continue;
    const entry = { key, command };
    if (command.startsWith('editor.') || command === 'cursorUndo') entry.when = 'editorTextFocus';
    // Plain Ctrl+letter keys belong to the shell while the terminal has focus.
    else if (/^ctrl\+[a-z]$/.test(normKey)) entry.when = '!terminalFocus';
    added.push(entry);
  }
  const entries = [...kept, ...added];
  // Ensure unconditional bindings never appear after conditional ones for the same normalized key
  // (KeybindingService resolves later entries first).
  const byNorm = new Map();
  for (const e of entries) {
    const nk = normalize(e.key);
    if (!byNorm.has(nk)) byNorm.set(nk, []);
    byNorm.get(nk).push(e);
  }
  for (const group of byNorm.values()) {
    if (group.length > 1) {
      group.sort((a, b) => (a.when ? 1 : 0) - (b.when ? 1 : 0));
    }
  }
  const ordered = [];
  const cursors = new Map();
  for (const e of entries) {
    const nk = normalize(e.key);
    const idx = cursors.get(nk) || 0;
    ordered.push(byNorm.get(nk)[idx]);
    cursors.set(nk, idx + 1);
  }
  // macOS layers its bindings over the Linux file, so both decide whether a key is shared.
  const layered = os === 'macos' ? [...bases.linux, ...ordered] : ordered;
  whenDifferences[os] = {};
  for (const entry of ordered) {
    const reason = carryWhen(entry, layered, dump);
    if (reason) whenDifferences[os][`${entry.key} ${entry.command}`] = reason;
  }
  fs.writeFileSync(path.join(keymapDir, `${os}.json`), render(ordered));
  fs.writeFileSync(path.join(fixtureDir, `vscode-keybindings-${os}.json`), render(parity));
  console.log(`${os}: ${kept.length} kept, ${added.length} added, ${parity.length} VS Code bindings in fixture`);
  console.log('  added: ' + added.map((e) => `${e.key}=${e.command}`).join(', '));
}
fs.writeFileSync(path.join(fixtureDir, 'when-differences.json'),
  JSON.stringify(whenDifferences, null, 2) + '\n');
