#!/usr/bin/env node
// Complete RustCode's default keymaps from a dump of VS Code's default keybindings.
//
// Usage:
//   node scripts/generate-keymaps.js <dump-dir> [--no-fixtures]
//   node scripts/generate-keymaps.js --list-commands
//
// <dump-dir> holds {windows,linux,macos}.keybindings.json as published by
// https://github.com/codebling/vs-code-default-keybindings (VS Code 1.149).
// Bindings RustCode already ships are kept as they are. For every command that
// RustCode registers (in `crates/rustcode-app/src/lib.rs`, `REMOTE_COMMANDS`,
// `all_phase4_to_6_command_ids()` / `*_COMMAND_IDS` slices including `parity_commands.rs`,
// and `handle_*` command dispatchers in `crates/rustcode-workbench/src/window.rs` and
// `window/*.rs`), VS Code's default keys are added when not already taken. Bindings then
// take VS Code's `when` clause when RustCode publishes every context key in it; the others
// are listed in tests/gui/fixtures/when-differences.json.
//
// Writes resources/default-keymaps/<os>.json and (unless `--no-fixtures` is passed), for
// the parity tests, VS Code's keys of the same commands to
// tests/gui/fixtures/vscode-keybindings-<os>.json.
'use strict';
const fs = require('fs');
const path = require('path');

const DEFAULT_REPO = path.resolve(__dirname, '..');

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

const FILE_EXTENSION_RE = /\.(?:jsonc?|rs|js|mjs|cjs|ts|tsx|jsx|md|toml|ya?ml|png|svg|html|css|txt|vsix|lock)$/i;
const COMMAND_ID_RE = /^~?[a-z][A-Za-z0-9_-]*(?:\.[A-Za-z0-9_-]+)*$/;

/** Strip comments and trailing commas outside strings, then parse JSONC. */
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
      const close = text.indexOf('*/', i + 2);
      i = close === -1 ? text.length : close + 1;
    } else {
      out += c;
    }
  }
  return JSON.parse(out.replace(/,(\s*[}\]])/g, '$1'));
}

/** Drop trailing inline `#[cfg(test)]` modules from a Rust source file. */
function stripRustTests(source) {
  return source.split(/^\s*#\[cfg\(test\)\]/m)[0];
}

/** Match a Rust raw string literal starting at `idx`, returning its end index (exclusive) or -1. */
function skipRawString(source, idx) {
  if (source[idx] !== 'r' || (source[idx + 1] !== '"' && source[idx + 1] !== '#')) return -1;
  let j = idx + 1;
  while (source[j] === '#') j++;
  if (source[j] !== '"') return -1;
  const hashes = '#'.repeat(j - idx - 1);
  const end = source.indexOf('"' + hashes, j + 1);
  return end === -1 ? source.length : end + 1 + hashes.length;
}

/** Strip Rust `//` and nested `/* ... *\/` comments while keeping string/char literals intact. */
function stripRustComments(source) {
  let out = '';
  let i = 0;
  while (i < source.length) {
    const c = source[i];
    const rawEnd = skipRawString(source, i);
    if (rawEnd !== -1) {
      out += source.slice(i, rawEnd);
      i = rawEnd;
      continue;
    }
    if (c === '"') {
      let j = i + 1;
      while (j < source.length && source[j] !== '"') j += source[j] === '\\' ? 2 : 1;
      out += source.slice(i, j + 1);
      i = j + 1;
    } else if (c === "'" && source[i + 1] === '\\') {
      let j = i + 3;
      while (j < source.length && source[j] !== "'") j++;
      out += source.slice(i, j + 1);
      i = j + 1;
    } else if (c === "'" && source[i + 2] === "'") {
      out += source.slice(i, i + 3);
      i += 3;
    } else if (c === '/' && source[i + 1] === '/') {
      while (i < source.length && source[i] !== '\n') i++;
    } else if (c === '/' && source[i + 1] === '*') {
      let depth = 1;
      i += 2;
      while (i < source.length && depth > 0) {
        if (source[i] === '/' && source[i + 1] === '*') {
          depth++;
          i += 2;
        } else if (source[i] === '*' && source[i + 1] === '/') {
          depth--;
          i += 2;
        } else {
          i++;
        }
      }
      out += ' ';
    } else {
      out += c;
      i++;
    }
  }
  return out;
}

/** Return `{ body, end }` for the balanced delimiter pair starting at `openIdx` (comment-stripped Rust). */
function readBalanced(src, openIdx, openCh, closeCh) {
  if (openIdx < 0 || src[openIdx] !== openCh) return null;
  let depth = 0;
  let i = openIdx;
  while (i < src.length) {
    const rawEnd = skipRawString(src, i);
    if (rawEnd !== -1) {
      i = rawEnd;
      continue;
    }
    const c = src[i];
    if (c === '"') {
      i++;
      while (i < src.length && src[i] !== '"') i += src[i] === '\\' ? 2 : 1;
    } else if (c === "'" && src[i + 1] === '\\') {
      i += 3;
      while (i < src.length && src[i] !== "'") i++;
    } else if (c === "'" && src[i + 2] === "'") {
      i += 2;
    } else if (c === openCh) {
      depth++;
    } else if (c === closeCh) {
      depth--;
      if (depth === 0) return { body: src.slice(openIdx + 1, i), end: i };
    }
    i++;
  }
  return null;
}

/** Validate that a string literal has the shape of a VS Code / RustCode command ID (not a filename or prose). */
function isValidCommandId(id) {
  return typeof id === 'string' && COMMAND_ID_RE.test(id) && !FILE_EXTENSION_RE.test(id);
}

/** Extract string literals inside a comment-stripped Rust slice expression `[ ... ]`. */
function collectStringLiterals(sliceBody, out) {
  let i = 0;
  while (i < sliceBody.length) {
    if (sliceBody[i] === '"') {
      let j = i + 1;
      while (j < sliceBody.length && sliceBody[j] !== '"') j += sliceBody[j] === '\\' ? 2 : 1;
      const lit = sliceBody.slice(i + 1, j);
      if (isValidCommandId(lit)) out.add(lit);
      i = j + 1;
    } else {
      i++;
    }
  }
}

/** Extract top-level string-literal arm patterns from a `match command_id { ... }` body. */
function extractMatchArmIds(body, out) {
  let i = 0;
  let state = 'pattern'; // 'pattern' | 'guard' | 'after_arrow' | 'expr' | 'block'
  let depth = 0;
  while (i < body.length) {
    const rawEnd = skipRawString(body, i);
    if (rawEnd !== -1) {
      i = rawEnd;
      continue;
    }
    const c = body[i];
    if (state === 'after_arrow') {
      if (/\s/.test(c)) {
        i++;
        continue;
      }
      if (c === '{') {
        state = 'block';
        depth = 1;
        i++;
        continue;
      }
      state = 'expr';
    }
    if (c === '"') {
      let j = i + 1;
      while (j < body.length && body[j] !== '"') j += body[j] === '\\' ? 2 : 1;
      if (state === 'pattern' && depth === 0) {
        const lit = body.slice(i + 1, j);
        if (isValidCommandId(lit)) out.add(lit);
      }
      i = j + 1;
    } else if (c === "'" && body[i + 1] === '\\') {
      i += 3;
      while (i < body.length && body[i] !== "'") i++;
      i++;
    } else if (c === "'" && body[i + 2] === "'") {
      i += 3;
    } else if (c === '{' || c === '(' || c === '[') {
      depth++;
      i++;
    } else if (c === '}' || c === ')' || c === ']') {
      depth--;
      if (state === 'block' && depth === 0 && c === '}') {
        let next = i + 1;
        while (next < body.length && /\s/.test(body[next])) next++;
        state = body[next] === '.' || body[next] === '?' ? 'expr' : 'pattern';
      }
      i++;
    } else if (depth === 0 && (state === 'pattern' || state === 'guard') && c === '=' && body[i + 1] === '>') {
      state = 'after_arrow';
      i += 2;
    } else if (
      depth === 0
      && state === 'pattern'
      && body.slice(i, i + 2) === 'if'
      && !/\w/.test(body[i - 1] || '')
      && !/\w/.test(body[i + 2] || '')
    ) {
      state = 'guard';
      i += 2;
    } else if (depth === 0 && state === 'expr' && c === ',') {
      state = 'pattern';
      i++;
    } else {
      i++;
    }
  }
}

/** Find the body `{ ... }` of every Rust function whose name matches `nameRe`. */
function extractFunctionBodies(cleanSrc, nameRe) {
  const bodies = [];
  const fnRe = /\bfn\s+([a-zA-Z_][a-zA-Z0-9_]*)\s*/g;
  let m;
  while ((m = fnRe.exec(cleanSrc)) !== null) {
    if (!nameRe.test(m[1])) continue;
    let cursor = m.index + m[0].length;
    if (cleanSrc[cursor] === '<') {
      const generics = readBalanced(cleanSrc, cursor, '<', '>');
      if (!generics) continue;
      cursor = generics.end + 1;
      while (cursor < cleanSrc.length && /\s/.test(cleanSrc[cursor])) cursor++;
    }
    if (cleanSrc[cursor] !== '(') continue;
    const params = readBalanced(cleanSrc, cursor, '(', ')');
    if (!params) continue;
    cursor = params.end + 1;
    while (cursor < cleanSrc.length && cleanSrc[cursor] !== '{' && cleanSrc[cursor] !== ';') {
      cursor++;
    }
    if (cleanSrc[cursor] !== '{') continue;
    const block = readBalanced(cleanSrc, cursor, '{', '}');
    if (block) bodies.push({ name: m[1], body: block.body });
  }
  return bodies;
}

/** Extract command IDs registered inside `crates/rustcode-app/src/lib.rs` (`register_builtin_commands`). */
function collectAppBuiltinCommands(cleanLibSrc, out) {
  const fns = extractFunctionBodies(cleanLibSrc, /^register_builtin_commands$/);
  const scopes = fns.length > 0 ? fns.map((f) => f.body) : [cleanLibSrc];
  for (const regBody of scopes) {
    for (const re of [
      /\.\s*commands\s*\.\s*register\s*\(\s*"([^"]+)"/g,
      /\bregister_queue_command\s*\(\s*[^,]+,\s*"([^"]+)"/g,
      /\bregister_sidebar_view_command\s*\(\s*[^,]+,\s*[^,]+,\s*"([^"]+)"/g,
      /\bregister_layout_cmd\s*\(\s*[^,]+,\s*"([^"]+)"/g,
    ]) {
      for (const m of regBody.matchAll(re)) {
        if (isValidCommandId(m[1])) out.add(m[1]);
      }
    }
    for (const m of regBody.matchAll(/\bfor\s+cmd_id\s+in\s*\[/g)) {
      const arr = readBalanced(regBody, m.index + m[0].length - 1, '[', ']');
      if (arr) collectStringLiterals(arr.body, out);
    }
    for (const m of regBody.matchAll(/\bfor\s*\(\s*cmd_id\s*,[^)]*\)\s*in\s*\[/g)) {
      const arr = readBalanced(regBody, m.index + m[0].length - 1, '[', ']');
      if (!arr) continue;
      let i = 0;
      while (i < arr.body.length) {
        if (arr.body[i] === '(') {
          const tup = readBalanced(arr.body, i, '(', ')');
          if (tup) {
            const first = tup.body.match(/^\s*"([^"]+)"/);
            if (first && isValidCommandId(first[1])) out.add(first[1]);
            i = tup.end + 1;
            continue;
          }
        }
        i++;
      }
    }
  }
}

/**
 * Discover all implemented/registered command IDs deterministically across:
 * - `crates/rustcode-app/src/lib.rs` (`register_builtin_commands`)
 * - `crates/rustcode-workbench/src/remote/mod.rs` (`REMOTE_COMMANDS`)
 * - `crates/rustcode-workbench/src/window.rs` and `crates/rustcode-workbench/src/window/*.rs`:
 *   - `const *_COMMAND_IDS: &[&str] = &[ ... ];` (consumed by `all_phase4_to_6_command_ids()`,
 *     including `phase4_editor.rs`, `phase5_workbench.rs`, `phase6_dev_git.rs`, `parity_commands.rs`)
 *   - inline string literals in `fn all_phase4_to_6_command_ids()`
 *   - `match command_id` arm patterns inside `fn handle_*` command handlers (including `commands.rs`
 *     and `parity_commands.rs`)
 */
function registeredCommands(repoRoot = DEFAULT_REPO) {
  const ids = new Set();

  const libPath = path.join(repoRoot, 'crates', 'rustcode-app', 'src', 'lib.rs');
  if (fs.existsSync(libPath)) {
    const cleanLib = stripRustComments(stripRustTests(fs.readFileSync(libPath, 'utf8')));
    collectAppBuiltinCommands(cleanLib, ids);
  }

  const remotePath = path.join(repoRoot, 'crates', 'rustcode-workbench', 'src', 'remote', 'mod.rs');
  if (fs.existsSync(remotePath)) {
    const cleanRemote = stripRustComments(stripRustTests(fs.readFileSync(remotePath, 'utf8')));
    const rm = cleanRemote.match(/\bconst\s+REMOTE_COMMANDS\s*:\s*&\[\s*\(\s*&str\s*,\s*&str\s*\)\s*\]\s*=\s*&\[/);
    if (rm) {
      const arr = readBalanced(cleanRemote, rm.index + rm[0].length - 1, '[', ']');
      if (arr) {
        for (const s of arr.body.matchAll(/\(\s*"([^"]+)"\s*,/g)) {
          if (isValidCommandId(s[1])) ids.add(s[1]);
        }
      }
    }
  }

  const windowFiles = [];
  const windowRs = path.join(repoRoot, 'crates', 'rustcode-workbench', 'src', 'window.rs');
  if (fs.existsSync(windowRs)) windowFiles.push(windowRs);
  const windowDir = path.join(repoRoot, 'crates', 'rustcode-workbench', 'src', 'window');
  if (fs.existsSync(windowDir)) {
    const subFiles = fs.readdirSync(windowDir)
      .filter((name) => name.endsWith('.rs'))
      .sort()
      .map((name) => path.join(windowDir, name));
    windowFiles.push(...subFiles);
  }

  for (const file of windowFiles) {
    const clean = stripRustComments(stripRustTests(fs.readFileSync(file, 'utf8')));

    for (const m of clean.matchAll(/\bconst\s+[A-Z0-9_]*COMMAND_IDS\s*:\s*&\[\s*&str\s*\]\s*=\s*&\[/g)) {
      const arr = readBalanced(clean, m.index + m[0].length - 1, '[', ']');
      if (arr) collectStringLiterals(arr.body, ids);
    }

    for (const fn of extractFunctionBodies(clean, /^all_phase4_to_6_command_ids$/)) {
      collectStringLiterals(fn.body, ids);
    }

    for (const fn of extractFunctionBodies(clean, /^handle_/)) {
      for (const mm of fn.body.matchAll(/\bmatch\s+(?:command_id|cmd_id)(?:\.trim\(\))?\s*\{/g)) {
        const block = readBalanced(fn.body, mm.index + mm[0].length - 1, '{', '}');
        if (block) extractMatchArmIds(block.body, ids);
      }
    }
  }

  return new Set([...ids].sort());
}

function isTypable(chord) {
  if (typeof chord !== 'string' || !chord.trim()) return false;
  const combos = chord.trim().split(/\s+/);
  return combos.length <= 2 && combos.every((combo) => {
    if (combo === '+') return true;
    const parts = combo.endsWith('++') ? [...combo.slice(0, -2).split('+'), '+'] : combo.split('+');
    const key = parts.pop();
    return Boolean(key) && parts.every((m) => MODIFIERS.has(m)) && (key.length === 1 || NAMED_KEYS.has(key));
  });
}

// Context keys VS Code's clauses read that RustCode publishes
// (`sync_when_context_keys` in `window.rs` + `sync_live_context_keys` in `phase5_workbench.rs`),
// and those that are never true here, so leaving them unset gives the same result.
const PUBLISHED_KEYS = [
  'editorTextFocus', 'editorFocus', 'textInputFocus', 'inputFocus', 'terminalFocus',
  'sideBarFocus', 'filesExplorerFocus', 'foldersViewVisible', 'explorerResourceIsRoot',
  'explorerViewletFocus', 'searchViewletFocus', 'scmViewletFocus', 'debugViewletFocus',
  'extensionsViewletFocus', 'panelFocus', 'inCommandPalette', 'notebookEditorFocused',
  'isWorkspaceTrusted', 'editorIsOpen', 'isInDiffEditor', 'isInDiffRightEditor',
  'textCompareEditorVisible', 'textCompareEditorActive', 'accessibleDiffViewerVisible',
  'quickDiffDecorationCount',
  'breadcrumbsPossible', 'breadcrumbsVisible', 'config.breadcrumbs.enabled',
  'isInMergeEditor', 'inSearchEditor',
  'findInputFocussed', 'findWidgetVisible', 'suggestWidgetVisible', 'foldingEnabled',
  'editorReadonly', 'editorHasSelection', 'editorHasMultipleSelections', 'selectionAnchorSet',
  'inSnippetMode', 'hasWordHighlights', 'editorTabMovesFocus', 'activeEditorIsPinned',
  'resourceScheme', 'operationInProgress',
  'activeEditorLangId', 'editorLangId', 'sideBarVisible', 'secondarySideBarVisible',
  'auxiliaryBarVisible', 'panelVisible', 'panelMaximized', 'inZenMode', 'isCenteredLayout',
  'editorHasCompletionItemProvider', 'editorHasDefinitionProvider',
  'editorHasImplementationProvider', 'editorHasRenameProvider',
  'editorHasDocumentFormattingProvider', 'editorHasCodeActionsProvider',
  'editorHasSignatureHelpProvider', 'canNavigateBack', 'canNavigateForward',
  'activeEditorGroupEmpty', 'inDebugMode', 'debugState', 'debuggersAvailable', 'inDebugRepl',
  'taskCommandsRegistered', 'terminalProcessSupported', 'workbench.scm.active', 'scmProvider',
  'activeViewlet', 'activePanel',
  'viewContainer.workbench.view.explorer.enabled',
  'viewContainer.workbench.view.extensions.enabled',
  'viewContainer.workbench.view.debug.enabled', 'workbench.panel.output.active',
  'workbench.panel.markers.active', 'workbench.view.search.active',
];
const NEVER_TRUE_KEYS = [
  'accessibilityHelpIsShown', 'accessibleViewIsShown', 'isSessionsWindow',
  'isAuxiliaryWindowFocusedContext', 'isIOS', 'inCompositeEditor', 'focusedSessionIsAttach',
  'terminalWebExtensionContributedProfile', 'layoutMode', 'inReferenceSearchEditor',
  'isInEmbeddedEditor',
];
const KNOWN_KEYS = new Set([...PUBLISHED_KEYS, ...NEVER_TRUE_KEYS]);
const FOCUS = /(?<![!\w.])(editorTextFocus|editorFocus|textInputFocus|terminalFocus)\b|!terminalFocus/;

/** Context keys a clause reads (quoted values and regex literals are not keys). */
const identifiers = (when) => when
  .replace(/'[^']*'/g, '')
  .replace(/\/[^/]*\//g, '')
  .match(/[A-Za-z_][\w.:-]*/g) || [];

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

/** Return true if any `&&`-conjunct contains both `key` and `!key` (e.g. `terminalFocus && !terminalFocus`). */
function hasContradictoryWhen(when) {
  if (!when) return false;
  for (const disj of when.split('||')) {
    const atoms = new Set(disj.split('&&').map((a) => a.trim()).filter(Boolean));
    for (const atom of atoms) {
      if (atom.startsWith('!') && atoms.has(atom.slice(1).trim())) return true;
    }
  }
  return false;
}

/**
 * Deduplicate atoms/disjuncts, drop contradictory conjuncts (`X && !X`), and collapse
 * single-atom tautologies (`!editorFocus || editorFocus` -> `undefined`).
 * Returns `'false'` (fail-closed) when every disjunct is a contradiction, `undefined` for
 * empty input or a tautology, or the simplified `when` string otherwise.
 */
function simplifyWhen(when) {
  if (!when || !when.trim()) return undefined;
  const cleanedDisjuncts = [];
  const seenDisj = new Set();
  const singleAtoms = new Set();
  let sawContradiction = false;

  for (const rawDisj of when.split('||')) {
    const atoms = [];
    const seenAtoms = new Set();
    let contradiction = false;
    for (const rawAtom of rawDisj.split('&&')) {
      const atom = rawAtom.trim();
      if (!atom || seenAtoms.has(atom)) continue;
      const opposite = atom.startsWith('!') ? atom.slice(1).trim() : `!${atom}`;
      if (seenAtoms.has(opposite)) {
        contradiction = true;
        sawContradiction = true;
        break;
      }
      seenAtoms.add(atom);
      atoms.push(atom);
    }
    if (contradiction || atoms.length === 0) continue;
    const joined = atoms.join(' && ');
    if (seenDisj.has(joined)) continue;
    seenDisj.add(joined);
    cleanedDisjuncts.push(joined);
    if (atoms.length === 1) singleAtoms.add(atoms[0]);
  }

  for (const atom of singleAtoms) {
    if (atom.startsWith('!') && singleAtoms.has(atom.slice(1).trim())) {
      return undefined;
    }
  }
  if (cleanedDisjuncts.length > 0) return cleanedDisjuncts.join(' || ');
  return sawContradiction ? 'false' : undefined;
}

/**
 * Give `entry` VS Code's `when` clause. Returns why it could not, or null.
 * Plain Ctrl+letter keys also yield to the terminal, as VS Code's shell skip list does,
 * without ever introducing `terminalFocus && !terminalFocus`.
 * Fails closed on contradictory clauses (never strips `entry.when`).
 */
function carryWhen(entry, entries, dump) {
  if (entry.command.startsWith('-')) return null;
  // VS Code splits open (`workbench.panel.output`) and close (`toggleOutput` when active);
  // RustCode uses `toggleOutput` for both opening and closing, so never make it close-only.
  if (entry.command === 'workbench.action.output.toggleOutput') {
    delete entry.when;
    return 'toggleOutput opens and closes Output without a separate focus binding';
  }
  const normKey = normalize(entry.key);
  const theirs = dump.filter((d) => d.command === entry.command && normalize(d.key) === normKey);
  if (theirs.length === 0 || theirs.some((d) => !d.when)) return null;
  const rawDisjuncts = [...new Set(theirs.flatMap((d) => d.when.split('||').map((p) => p.trim())))];
  const simplifiedBase = simplifyWhen(rawDisjuncts.join(' || '));
  if (simplifiedBase === 'false') {
    return 'contradictory when clause';
  }
  const isShared = entries.some(
    (e) => !e.command.startsWith('-') && e.command !== entry.command && normalize(e.key) === normKey,
  );
  if (isShared) {
    return 'key shared with another RustCode binding';
  }
  const ctrlLetter = /^ctrl\+[a-z]$/.test(normKey);
  if (simplifiedBase === undefined) {
    // Complementary clauses (e.g. `!editorFocus || editorFocus`) mean unconditional.
    if (ctrlLetter) {
      entry.when = '!terminalFocus';
    } else {
      delete entry.when;
    }
    return null;
  }
  const disjuncts = simplifiedBase.split('||').map((p) => p.trim());
  const missing = [...new Set(disjuncts.flatMap(identifiers))].filter((k) => !KNOWN_KEYS.has(k));
  if (missing.length > 0) return `RustCode does not publish ${missing.join(', ')}`;
  if (disjuncts.some((d) => d.includes('('))) return 'parenthesised clause';
  const guarded = disjuncts
    .map((d) => (ctrlLetter && !FOCUS.test(d) && !/\bterminalFocus\b/.test(d) ? `${d} && !terminalFocus` : d))
    .join(' || ');
  const finalWhen = simplifyWhen(guarded);
  if (finalWhen === 'false') {
    return 'contradictory when clause';
  }
  if (finalWhen === undefined) {
    if (ctrlLetter) {
      entry.when = '!terminalFocus';
    } else {
      delete entry.when;
    }
  } else {
    entry.when = finalWhen;
  }
  return null;
}

/**
 * Ensure unconditional bindings never appear after conditional ones for the same normalized
 * key (KeybindingService resolves later entries first). When `dump` is provided, pairs of
 * bindings that both appear on the same normalized key in the VS Code dump (ignoring
 * `neverMatch` sentinels) also follow VS Code's dump order so later-wins precedence matches.
 */
function orderEntries(entries, dump = null) {
  const dumpLastIdx = new Map();
  if (Array.isArray(dump)) {
    for (let i = 0; i < dump.length; i++) {
      const d = dump[i];
      if (!d || typeof d.key !== 'string' || typeof d.command !== 'string') continue;
      if (d.when && d.when.includes('neverMatch')) continue;
      dumpLastIdx.set(`${normalize(d.key)}\0${d.command}`, i);
    }
  }
  const byNorm = new Map();
  entries.forEach((e, origIdx) => {
    const nk = normalize(e.key);
    if (!byNorm.has(nk)) byNorm.set(nk, []);
    byNorm.get(nk).push({ entry: e, origIdx, nk });
  });
  const sortBucketByDump = (bucket) => {
    if (dumpLastIdx.size === 0 || bucket.length < 2) return bucket;
    const out = [...bucket];
    const slots = [];
    const inDump = [];
    for (let i = 0; i < bucket.length; i++) {
      const item = bucket[i];
      if (item.entry.command.startsWith('-')) continue;
      const dumpIdx = dumpLastIdx.get(`${item.nk}\0${item.entry.command}`);
      if (dumpIdx !== undefined) {
        slots.push(i);
        inDump.push({ item, dumpIdx });
      }
    }
    if (inDump.length > 1) {
      inDump.sort((a, b) => (a.dumpIdx - b.dumpIdx) || (a.item.origIdx - b.item.origIdx));
      for (let i = 0; i < slots.length; i++) {
        out[slots[i]] = inDump[i].item;
      }
    }
    return out;
  };
  for (const [nk, group] of byNorm.entries()) {
    if (group.length > 1) {
      const uncond = sortBucketByDump(group.filter((x) => !x.entry.when));
      const cond = sortBucketByDump(group.filter((x) => Boolean(x.entry.when)));
      byNorm.set(nk, [...uncond, ...cond]);
    }
  }
  const ordered = [];
  const cursors = new Map();
  for (const e of entries) {
    const nk = normalize(e.key);
    const idx = cursors.get(nk) || 0;
    ordered.push(byNorm.get(nk)[idx].entry);
    cursors.set(nk, idx + 1);
  }
  return ordered;
}

// VS Code binds these only in contexts RustCode cannot express; a global binding would
// swallow ordinary editor keys.
const SKIPPED_COMMANDS = new Set([
  'workbench.action.terminal.focus', 'mergeEditor.acceptMerge', 'notebook.cell.execute',
  'search.action.openInEditor',
]);

const render = (list) => '[\n' + list.map((e) => '  ' + JSON.stringify(e)).join(',\n') + '\n]\n';

function generateKeymaps({
  dumpDir,
  repoRoot = DEFAULT_REPO,
  keymapDir = path.join(repoRoot, 'resources', 'default-keymaps'),
  fixtureDir = path.join(repoRoot, 'tests', 'gui', 'fixtures'),
  writeFixtures = true,
  quiet = false,
}) {
  fs.mkdirSync(keymapDir, { recursive: true });
  if (writeFixtures) fs.mkdirSync(fixtureDir, { recursive: true });

  const registered = registeredCommands(repoRoot);
  const read = (os) => {
    const file = path.join(keymapDir, `${os}.json`);
    return fs.existsSync(file) ? parseJsonc(fs.readFileSync(file, 'utf8')) : null;
  };
  // Windows shares the Ctrl keymap Linux started from when absent.
  const bases = {
    linux: read('linux') || [],
    macos: read('macos') || [],
    windows: read('windows') || read('linux') || [],
  };
  const whenDifferences = {};
  const results = {};

  for (const os of ['windows', 'linux', 'macos']) {
    const dump = parseJsonc(fs.readFileSync(path.join(dumpDir, `${os}.keybindings.json`), 'utf8'));
    const kept = bases[os].map((e) => ({ ...e }));
    const boundPairs = new Set(kept.map((e) => `${normalize(e.key)}\0${e.command}`));
    const takenKeys = new Set(kept.filter((e) => !e.command.startsWith('-')).map((e) => normalize(e.key)));
    const added = [];
    const parity = [];

    for (const { key, command, when: dumpWhen } of dump) {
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
      if (dumpWhen && dumpWhen.includes('neverMatch')) continue;
      if (SKIPPED_COMMANDS.has(command) || boundPairs.has(`${normKey}\0${command}`) || takenKeys.has(normKey)) {
        continue;
      }
      if (added.some((e) => normalize(e.key) === normKey)) continue;
      const entry = { key, command };
      if (command.startsWith('editor.') || command === 'cursorUndo' || command === 'cursorRedo') {
        entry.when = 'editorTextFocus';
      } else if (command.startsWith('workbench.action.terminal.') && dumpWhen && /\bterminalFocus\b/.test(dumpWhen)) {
        entry.when = 'terminalFocus';
      } else if (/^ctrl\+[a-z]$/.test(normKey)) {
        // Plain Ctrl+letter keys belong to the shell while the terminal has focus.
        entry.when = '!terminalFocus';
      }
      added.push(entry);
    }

    const entries = [...kept, ...added];
    // macOS layers its bindings over the Linux file, so both decide whether a key is shared.
    const linuxEffective = results.linux ? results.linux.ordered : bases.linux;
    const layered = os === 'macos' ? [...linuxEffective, ...entries] : entries;
    whenDifferences[os] = {};
    for (const entry of entries) {
      const reason = carryWhen(entry, layered, dump);
      if (reason) whenDifferences[os][`${entry.key} ${entry.command}`] = reason;
    }
    // Order after carryWhen so unconditional bindings precede conditional ones and shared keys follow VS Code dump order.
    const ordered = orderEntries(entries, dump);

    fs.writeFileSync(path.join(keymapDir, `${os}.json`), render(ordered));
    if (writeFixtures) {
      fs.writeFileSync(path.join(fixtureDir, `vscode-keybindings-${os}.json`), render(parity));
    }
    results[os] = { kept, added, ordered, parity };
    if (!quiet) {
      console.log(`${os}: ${kept.length} kept, ${added.length} added, ${parity.length} VS Code bindings in fixture`);
      console.log('  added: ' + added.map((e) => `${e.key}=${e.command}`).join(', '));
    }
  }

  if (writeFixtures) {
    fs.writeFileSync(
      path.join(fixtureDir, 'when-differences.json'),
      JSON.stringify(whenDifferences, null, 2) + '\n',
    );
  }
  return { registered, results, whenDifferences };
}

function main(argv = process.argv.slice(2)) {
  if (argv.includes('--list-commands')) {
    for (const id of registeredCommands(DEFAULT_REPO)) console.log(id);
    return;
  }
  const writeFixtures = !argv.includes('--no-fixtures');
  const positional = argv.filter((arg) => !arg.startsWith('--'));
  const dumpDir = positional[0];
  if (!dumpDir) {
    console.error('usage: node scripts/generate-keymaps.js <dump-dir> [--no-fixtures] | --list-commands');
    process.exit(2);
  }
  generateKeymaps({ dumpDir, writeFixtures });
}

if (require.main === module) {
  main();
}

module.exports = {
  NAMED_KEYS,
  MODIFIERS,
  MODIFIER_ALIASES,
  PUBLISHED_KEYS,
  NEVER_TRUE_KEYS,
  KNOWN_KEYS,
  SKIPPED_COMMANDS,
  parseJsonc,
  stripRustTests,
  stripRustComments,
  isValidCommandId,
  registeredCommands,
  isTypable,
  identifiers,
  normalize,
  hasContradictoryWhen,
  simplifyWhen,
  carryWhen,
  orderEntries,
  render,
  generateKeymaps,
};
