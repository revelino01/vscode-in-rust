'use strict';

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');

const { REPO_ROOT } = require('./helpers');
const gen = require(path.join(REPO_ROOT, 'scripts', 'generate-keymaps.js'));

const KEYMAP_DIR = path.join(REPO_ROOT, 'resources', 'default-keymaps');
const readKeymap = (name) => JSON.parse(fs.readFileSync(path.join(KEYMAP_DIR, `${name}.json`), 'utf8'));

function findBinding(entries, key, command) {
  const nk = gen.normalize(key);
  return entries.find((e) => gen.normalize(e.key) === nk && e.command === command);
}

function findIndex(entries, key, command) {
  const nk = gen.normalize(key);
  return entries.findIndex((e) => gen.normalize(e.key) === nk && e.command === command);
}

function withTempDir(fn) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcode-keymap-test-'));
  try {
    return fn(dir);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
}

describe('generate-keymaps command discovery and helpers', () => {
  test('registeredCommands discovers commands across app, remote, slices, and window handlers without filenames', () => {
    const first = [...gen.registeredCommands(REPO_ROOT)];
    const second = [...gen.registeredCommands(REPO_ROOT)];
    assert.deepStrictEqual(first, second, 'command discovery must be deterministic');
    assert.deepStrictEqual(first, [...first].sort(), 'command discovery must return sorted IDs');

    const ids = new Set(first);
    // Built-in app commands (including single-segment IDs)
    for (const id of [
      'undo',
      'redo',
      'renameFile',
      'deleteFile',
      'cursorUndo',
      'workbench.action.focusSideBar',
      'workbench.action.zoomReset',
      'workbench.action.showCommands',
      'workbench.action.terminal.toggleTerminal',
      'workbench.action.terminal.focus',
      'workbench.action.output.toggleOutput',
    ]) {
      assert.ok(ids.has(id), `expected built-in command '${id}'`);
    }
    // Remote commands
    assert.ok(ids.has('workbench.action.remote.showMenu'));
    assert.ok(ids.has('remote-ssh.connectToHost'));
    // Window slices & dispatch arms (previously missed when only scanning lib.rs)
    for (const id of [
      'expandLineSelection',
      'editor.foldLevel1',
      'editor.foldRecursively',
      'editor.unfoldRecursively',
      'workbench.action.copyEditorToNewWindow',
      'workbench.action.pinEditor',
      'workbench.action.editor.changeLanguageMode',
      'workbench.files.action.compareWithSaved',
      'workbench.files.action.compareWithClipboard',
      'git.push',
      'workbench.action.debug.restartFrame',
      'editor.action.goToReferences',
      'workbench.action.debug.stepOut',
      'workbench.action.editor.nextChange',
      'workbench.action.editor.previousChange',
      'editor.action.accessibleDiffViewer.next',
      'editor.action.accessibleDiffViewer.prev',
      'closeAccessibleDiffViewer',
      'breadcrumbs.toggleToOn',
    ]) {
      assert.ok(ids.has(id), `expected window command '${id}'`);
    }
    // Non-command filenames must be excluded
    for (const bad of ['settings.json', 'keybindings.json', 'launch.json']) {
      assert.ok(!ids.has(bad), `filename '${bad}' must not be discovered as a command`);
    }
    for (const id of ids) {
      assert.ok(gen.isValidCommandId(id), `unexpected invalid command id '${id}'`);
    }
  });

  test('registeredCommands reads parity_commands.rs slices and match arms while ignoring comments, guards, bodies, titles, and tests', () => {
    withTempDir((tmp) => {
      const appDir = path.join(tmp, 'crates', 'rustcode-app', 'src');
      const winDir = path.join(tmp, 'crates', 'rustcode-workbench', 'src', 'window');
      fs.mkdirSync(appDir, { recursive: true });
      fs.mkdirSync(winDir, { recursive: true });

      fs.writeFileSync(
        path.join(appDir, 'lib.rs'),
        `
        impl App {
          fn register_builtin_commands(&self) {
            self.commands.register("app.direct", |_| Ok(json!({ "opened": "settings.json" })));
            self.commands
                .register("app.multilineRegister", |_| Ok(json!({})));
            self.register_queue_command(&mut store, "undo", json!({ "undone": true }));
            self.register_sidebar_view_command(&mut store, &layout, "workbench.view.custom", "not.a.command", json!({}));
            for cmd_id in ["app.loopOne", "renameFile"] {}
            for (cmd_id, key) in [("app.tupleOne", "not.a.tuple.cmd")] {}
          }
        }
        #[cfg(test)]
        mod tests {
          fn t() { self.commands.register("test.only.cmd", |_| Ok(())); }
        }
        `,
      );

      fs.writeFileSync(
        path.join(winDir, 'parity_commands.rs'),
        `
        // "comment.line.cmd"
        /* outer /* "nested.comment.cmd" */ "block.comment.cmd" */
        pub(super) const PARITY_COMMAND_IDS: &[&str] = &[
          "saveAll",
          "copyFilePath",
          "workbench.action.focusAboveGroup",
        ];
        pub(super) fn parity_command_title(command_id: &str) -> Option<&'static str> {
          Some(match command_id {
            "title.only.unimplemented" => "Title Only",
            _ => return None,
          })
        }
        impl WorkbenchWindow {
          pub(super) fn handle_parity_command(&mut self, command_id: &str) -> bool {
            match command_id {
              "revealFileInOS" | "workbench.action.keepEditor" => {
                let _quote = '\\'';
                let _slash = '\\\\';
                let _hex = '\\x27';
                let _url = "https://example.com";
                let _body = "body.not.a.cmd";
              }
              "editor.action.changeAll" if self.flag == "guard.not.a.cmd" => self.run("arg.not.a.cmd"),
              "editor.toggleFold" => if self.ok { "branch.a" } else { "branch.b" },
              "editor.action.showHover" => { self.prep("inner.not.a.cmd") }.finish(),
              "after.escaped.quote" => { let _b = b'\\''; },
              _ => return false,
            }
            true
          }
        }
        #[cfg(test)]
        mod tests {
          const FAKE_COMMAND_IDS: &[&str] = &["test.slice.cmd"];
        }
        `,
      );

      const ids = gen.registeredCommands(tmp);
      for (const expected of [
        'app.direct',
        'app.multilineRegister',
        'undo',
        'workbench.view.custom',
        'app.loopOne',
        'renameFile',
        'app.tupleOne',
        'saveAll',
        'copyFilePath',
        'workbench.action.focusAboveGroup',
        'revealFileInOS',
        'workbench.action.keepEditor',
        'editor.action.changeAll',
        'editor.toggleFold',
        'editor.action.showHover',
        'after.escaped.quote',
      ]) {
        assert.ok(ids.has(expected), `missing expected command '${expected}'`);
      }
      for (const rejected of [
        'settings.json',
        'not.a.command',
        'not.a.tuple.cmd',
        'test.only.cmd',
        'comment.line.cmd',
        'nested.comment.cmd',
        'block.comment.cmd',
        'title.only.unimplemented',
        'body.not.a.cmd',
        'guard.not.a.cmd',
        'arg.not.a.cmd',
        'branch.a',
        'branch.b',
        'inner.not.a.cmd',
        'test.slice.cmd',
      ]) {
        assert.ok(!ids.has(rejected), `must NOT include '${rejected}'`);
      }
    });
  });

  test('normalize, isTypable, simplifyWhen, hasContradictoryWhen, carryWhen, and orderEntries', () => {
    assert.equal(gen.normalize('Control+Shift+P'), 'ctrl+shift+p');
    assert.equal(gen.normalize('Command+Option+Left'), 'alt+cmd+left');
    assert.equal(gen.normalize('Ctrl+K  Shift+Ctrl+S'), 'ctrl+k ctrl+shift+s');
    assert.equal(gen.normalize('ctrl++'), 'ctrl++');
    assert.equal(gen.normalize('+'), '+');

    assert.equal(gen.isTypable('ctrl+numpad0'), true);
    assert.equal(gen.isTypable('ctrl+numpad_add'), true);
    assert.equal(gen.isTypable('ctrl+k ctrl+shift+s'), true);
    assert.equal(gen.isTypable('ctrl++'), true);
    assert.equal(gen.isTypable('f13'), false);
    assert.equal(gen.isTypable('ctrl+a ctrl+b ctrl+c'), false);
    assert.equal(gen.isTypable(''), false);

    assert.equal(gen.hasContradictoryWhen('terminalFocus && !terminalFocus'), true);
    assert.equal(gen.hasContradictoryWhen('editorTextFocus && !editorReadonly'), false);
    assert.equal(gen.simplifyWhen('!editorFocus || editorFocus'), undefined);
    assert.equal(gen.simplifyWhen('terminalFocus && !terminalFocus'), 'false');
    assert.equal(
      gen.simplifyWhen('terminalFocus && !terminalFocus || editorTextFocus'),
      'editorTextFocus',
    );
    assert.equal(
      gen.simplifyWhen('editorTextFocus && !editorReadonly && editorTextFocus'),
      'editorTextFocus && !editorReadonly',
    );

    // carryWhen must fail closed on a contradictory dump clause (never delete entry.when)
    const badEntry = { key: 'ctrl+v', command: 'workbench.action.terminal.paste', when: 'terminalFocus' };
    const badDump = [{ key: 'ctrl+v', command: 'workbench.action.terminal.paste', when: 'terminalFocus && !terminalFocus' }];
    assert.equal(gen.carryWhen(badEntry, [badEntry], badDump), 'contradictory when clause');
    assert.equal(badEntry.when, 'terminalFocus');

    // carryWhen must NOT strip entry.when on a shared key even if dump simplifies to a tautology
    const sharedA = { key: 'shift+alt+c', command: 'copyFilePath', when: '!editorFocus' };
    const sharedB = { key: 'shift+alt+c', command: 'other.command', when: 'editorFocus' };
    const tautDump = [
      { key: 'shift+alt+c', command: 'copyFilePath', when: '!editorFocus' },
      { key: 'shift+alt+c', command: 'copyFilePath', when: 'editorFocus' },
    ];
    assert.equal(gen.carryWhen(sharedA, [sharedA, sharedB], tautDump), 'key shared with another RustCode binding');
    assert.equal(sharedA.when, '!editorFocus');

    // carryWhen keeps !terminalFocus when a plain ctrl+letter simplifies to a tautology
    const ctrlTaut = { key: 'ctrl+o', command: 'workbench.action.files.openFile', when: '!terminalFocus' };
    const ctrlTautDump = [
      { key: 'ctrl+o', command: 'workbench.action.files.openFile', when: '!editorFocus' },
      { key: 'ctrl+o', command: 'workbench.action.files.openFile', when: 'editorFocus' },
    ];
    assert.equal(gen.carryWhen(ctrlTaut, [ctrlTaut], ctrlTautDump), null);
    assert.equal(ctrlTaut.when, '!terminalFocus');

    // carryWhen must never produce `terminalFocus && !terminalFocus` on ctrl+v
    const termPaste = { key: 'ctrl+v', command: 'workbench.action.terminal.paste' };
    const pasteDump = [{ key: 'ctrl+v', command: 'workbench.action.terminal.paste', when: 'terminalFocus' }];
    assert.equal(gen.carryWhen(termPaste, [termPaste], pasteDump), null);
    assert.equal(termPaste.when, 'terminalFocus');

    // carryWhen adds !terminalFocus to plain ctrl+letter when no focus key is present
    const openFile = { key: 'ctrl+o', command: 'workbench.action.files.openFile' };
    const openDump = [{ key: 'ctrl+o', command: 'workbench.action.files.openFile', when: '!isSessionsWindow' }];
    assert.equal(gen.carryWhen(openFile, [openFile], openDump), null);
    assert.equal(openFile.when, '!isSessionsWindow && !terminalFocus');

    // carryWhen collapses complementary `!editorFocus || editorFocus` to unconditional
    const copyPath = { key: 'shift+alt+c', command: 'copyFilePath', when: '!editorFocus' };
    const copyDump = [
      { key: 'shift+alt+c', command: 'copyFilePath', when: '!editorFocus' },
      { key: 'shift+alt+c', command: 'copyFilePath', when: 'editorFocus' },
    ];
    assert.equal(gen.carryWhen(copyPath, [copyPath], copyDump), null);
    assert.equal(copyPath.when, undefined);

    // carryWhen recognizes newly published quick-diff and breadcrumbs context keys
    const nextChange = { key: 'alt+f5', command: 'workbench.action.editor.nextChange' };
    const nextChangeWhen = "editorTextFocus && !textCompareEditorActive && quickDiffDecorationCount != '0'";
    assert.equal(
      gen.carryWhen(nextChange, [nextChange], [{ key: 'alt+f5', command: 'workbench.action.editor.nextChange', when: nextChangeWhen }]),
      null,
    );
    assert.equal(nextChange.when, nextChangeWhen);

    const toggleBc = { key: 'ctrl+shift+.', command: 'breadcrumbs.toggleToOn' };
    assert.equal(
      gen.carryWhen(toggleBc, [toggleBc], [{ key: 'ctrl+shift+.', command: 'breadcrumbs.toggleToOn', when: '!config.breadcrumbs.enabled' }]),
      null,
    );
    assert.equal(toggleBc.when, '!config.breadcrumbs.enabled');

    const focusBc = { key: 'ctrl+shift+.', command: 'breadcrumbs.focusAndSelect' };
    assert.equal(
      gen.carryWhen(focusBc, [focusBc], [{ key: 'ctrl+shift+.', command: 'breadcrumbs.focusAndSelect', when: 'breadcrumbsPossible && breadcrumbsVisible' }]),
      null,
    );
    assert.equal(focusBc.when, 'breadcrumbsPossible && breadcrumbsVisible');

    const closeAccDiff = { key: 'escape', command: 'closeAccessibleDiffViewer' };
    assert.equal(
      gen.carryWhen(closeAccDiff, [closeAccDiff], [{ key: 'escape', command: 'closeAccessibleDiffViewer', when: 'accessibleDiffViewerVisible' }]),
      null,
    );
    assert.equal(closeAccDiff.when, 'accessibleDiffViewerVisible');

    const nextAccDiff = { key: 'f7', command: 'editor.action.accessibleDiffViewer.next' };
    assert.equal(
      gen.carryWhen(nextAccDiff, [nextAccDiff], [{ key: 'f7', command: 'editor.action.accessibleDiffViewer.next', when: 'isInDiffEditor' }]),
      null,
    );
    assert.equal(nextAccDiff.when, 'isInDiffEditor');

    // orderEntries puts unconditional bindings before conditional ones for the same chord
    const ordered = gen.orderEntries([
      { key: 'f6', command: 'workbench.action.debug.pause', when: "debugState == 'running'" },
      { key: 'ctrl+s', command: 'workbench.action.files.save' },
      { key: 'f6', command: 'workbench.action.focusNextPart' },
    ]);
    assert.deepStrictEqual(
      ordered.filter((e) => e.key === 'f6').map((e) => e.command),
      ['workbench.action.focusNextPart', 'workbench.action.debug.pause'],
    );

    // orderEntries with a VS Code dump reorders shared conditional bindings to match dump order (later wins)
    const dumpOrdered = gen.orderEntries(
      [
        { key: 'ctrl+shift+.', command: 'breadcrumbs.focusAndSelect', when: 'editorIsOpen' },
        { key: 'ctrl+shift+.', command: 'custom.local.binding', when: 'customCtx' },
        { key: 'ctrl+shift+.', command: 'editor.action.inPlaceReplace.down', when: 'editorTextFocus && !editorReadonly' },
      ],
      [
        { key: 'ctrl+shift+.', command: 'editor.action.inPlaceReplace.down', when: 'editorTextFocus && !editorReadonly' },
        { key: 'ctrl+shift+.', command: 'breadcrumbs.focusAndSelect', when: 'breadcrumbsPossible && breadcrumbsVisible' },
      ],
    );
    assert.deepStrictEqual(
      dumpOrdered.map((e) => e.command),
      ['editor.action.inPlaceReplace.down', 'custom.local.binding', 'breadcrumbs.focusAndSelect'],
    );
  });

  test('generateKeymaps adds parity commands and secondary shortcuts from a synthetic dump', () => {
    withTempDir((tmp) => {
      const repoDir = path.join(tmp, 'repo');
      const dumpDir = path.join(tmp, 'dump');
      const keymapDir = path.join(tmp, 'out-keymaps');
      const fixtureDir = path.join(tmp, 'out-fixtures');
      fs.mkdirSync(path.join(repoDir, 'crates', 'rustcode-app', 'src'), { recursive: true });
      fs.mkdirSync(path.join(repoDir, 'crates', 'rustcode-workbench', 'src', 'window'), { recursive: true });
      fs.mkdirSync(dumpDir, { recursive: true });
      fs.mkdirSync(keymapDir, { recursive: true });

      fs.writeFileSync(
        path.join(repoDir, 'crates', 'rustcode-app', 'src', 'lib.rs'),
        `fn register_builtin_commands(&self) {
          self.register_queue_command(&mut s, "workbench.action.showCommands", json!({}));
          self.register_queue_command(&mut s, "workbench.view.search", json!({}));
        }`,
      );
      fs.writeFileSync(
        path.join(repoDir, 'crates', 'rustcode-workbench', 'src', 'window', 'parity_commands.rs'),
        `pub(super) const PARITY_COMMAND_IDS: &[&str] = &["saveAll", "workbench.action.files.openFile", "workbench.action.terminal.paste", "workbench.action.terminal.clear"];`,
      );

      for (const osName of ['windows', 'linux', 'macos']) {
        const mod = osName === 'macos' ? 'cmd' : 'ctrl';
        fs.writeFileSync(
          path.join(keymapDir, `${osName}.json`),
          JSON.stringify([{ key: `${mod}+shift+p`, command: 'workbench.action.showCommands' }]),
        );
        fs.writeFileSync(
          path.join(dumpDir, `${osName}.keybindings.json`),
          JSON.stringify([
            { key: `${mod}+shift+p`, command: 'workbench.action.showCommands' },
            { key: 'f1', command: 'workbench.action.showCommands' },
            { key: 'escape k', command: 'saveAll' },
            { key: `${mod}+k s`, command: 'saveAll' },
            { key: 'ctrl+o', command: 'workbench.action.files.openFile' },
            { key: 'ctrl+v', command: 'workbench.action.terminal.paste', when: 'terminalFocus' },
            { key: 'ctrl+l', command: 'workbench.action.terminal.clear', when: 'terminalFocus && unpublishedTermKey' },
            { key: 'ctrl+shift+f', command: 'workbench.view.search', when: 'neverMatch =~ /doesNotMatch/' },
            { key: 'ctrl+alt+z', command: 'unregistered.fake.command' },
          ]),
        );
      }

      gen.generateKeymaps({ dumpDir, repoRoot: repoDir, keymapDir, fixtureDir, writeFixtures: false, quiet: true });
      assert.equal(fs.existsSync(fixtureDir), false, '--no-fixtures must not create fixture dir');

      const win = JSON.parse(fs.readFileSync(path.join(keymapDir, 'windows.json'), 'utf8'));
      assert.ok(findBinding(win, 'f1', 'workbench.action.showCommands'), 'should add secondary key f1');
      assert.ok(findBinding(win, 'ctrl+k s', 'saveAll'), 'should add single-word parity command saveAll');
      assert.equal(findBinding(win, 'escape k', 'saveAll'), undefined, 'must skip escape-prefixed chords');
      assert.equal(findBinding(win, 'ctrl+o', 'workbench.action.files.openFile').when, '!terminalFocus');
      assert.equal(findBinding(win, 'ctrl+v', 'workbench.action.terminal.paste').when, 'terminalFocus');
      assert.equal(findBinding(win, 'ctrl+l', 'workbench.action.terminal.clear').when, 'terminalFocus');
      assert.equal(findBinding(win, 'ctrl+shift+f', 'workbench.view.search'), undefined, 'must skip neverMatch');
      assert.equal(findBinding(win, 'ctrl+alt+z', 'unregistered.fake.command'), undefined, 'must skip unregistered');

      // Verify orderEntries runs AFTER carryWhen strips `when` (toggleOutput becomes unconditional and moves first)
      const orderDir = path.join(tmp, 'order-keymaps');
      const orderDump = path.join(tmp, 'order-dump');
      fs.mkdirSync(orderDir, { recursive: true });
      fs.mkdirSync(orderDump, { recursive: true });
      for (const osName of ['windows', 'linux', 'macos']) {
        fs.writeFileSync(
          path.join(orderDir, `${osName}.json`),
          JSON.stringify([
            { key: 'ctrl+shift+u', command: 'other.conditional', when: 'editorTextFocus' },
            { key: 'ctrl+shift+u', command: 'workbench.action.output.toggleOutput', when: 'workbench.panel.output.active' },
          ]),
        );
        fs.writeFileSync(path.join(orderDump, `${osName}.keybindings.json`), '[]');
      }
      gen.generateKeymaps({ dumpDir: orderDump, repoRoot: repoDir, keymapDir: orderDir, writeFixtures: false, quiet: true });
      const reordered = JSON.parse(fs.readFileSync(path.join(orderDir, 'windows.json'), 'utf8'));
      assert.deepStrictEqual(
        reordered.map((e) => [e.command, e.when]),
        [
          ['workbench.action.output.toggleOutput', undefined],
          ['other.conditional', 'editorTextFocus'],
        ],
      );

      // Verify stripRustComments handles escaped single quote `'\\''` without eating subsequent code
      assert.equal(
        gen.stripRustComments("let a = '\\''; /* drop */ let b = '\"'; // drop\nlet c = 1;").trim(),
        "let a = '\\'';   let b = '\"'; \nlet c = 1;",
      );
    });
  });

  test('CLI --list-commands exits 0 and prints registered commands', () => {
    const out = execFileSync(process.execPath, [path.join(REPO_ROOT, 'scripts', 'generate-keymaps.js'), '--list-commands'], {
      encoding: 'utf8',
    });
    const lines = out.trim().split(/\r?\n/);
    assert.ok(lines.length > 200, `expected >200 commands, got ${lines.length}`);
    assert.ok(lines.includes('workbench.action.copyEditorToNewWindow'));
    assert.ok(lines.includes('editor.foldRecursively'));
    assert.ok(!lines.includes('settings.json'));
  });
});

describe('default keymaps structural integrity and VS Code 1.149 parity', () => {
  for (const osName of ['windows', 'linux', 'macos']) {
    test(`${osName}.json is valid, typable, conflict-free, unshadowed, and free of contradictory/tautological when clauses`, () => {
      const entries = readKeymap(osName);
      assert.ok(Array.isArray(entries) && entries.length > 140, `${osName}: unexpected entry count ${entries.length}`);

      const seenExact = new Map();
      const seenTriple = new Set();
      const seenChords = new Map();
      const singleKeys = new Set();
      const chordPrefixes = new Set();

      for (const entry of entries) {
        assert.equal(typeof entry.key, 'string');
        assert.equal(typeof entry.command, 'string');
        assert.ok(entry.command.trim().length > 0, `${osName}: empty command`);
        assert.ok(gen.isTypable(entry.key), `${osName}: non-typable key '${entry.key}'`);
        if (entry.when !== undefined) {
          assert.equal(typeof entry.when, 'string');
          assert.ok(entry.when.trim().length > 0, `${osName}: empty when clause on '${entry.key}'`);
          assert.equal(
            gen.hasContradictoryWhen(entry.when),
            false,
            `${osName}: contradictory when clause on '${entry.key} ${entry.command}': ${entry.when}`,
          );
          assert.notEqual(
            gen.simplifyWhen(entry.when),
            undefined,
            `${osName}: tautological when clause on '${entry.key} ${entry.command}': ${entry.when}`,
          );
          assert.notEqual(
            gen.simplifyWhen(entry.when),
            'false',
            `${osName}: contradictory simplified when clause on '${entry.key} ${entry.command}': ${entry.when}`,
          );
          assert.ok(
            !/\bsideBarFocus\b/.test(entry.when),
            `${osName}: '${entry.key} ${entry.command}' must not gate on broad sideBarFocus`,
          );
        }

        const norm = gen.normalize(entry.key);
        const whenKey = entry.when ?? null;
        const triple = `${norm}\0${whenKey}\0${entry.command}`;
        assert.ok(!seenTriple.has(triple), `${osName}: duplicate entry ${entry.key} -> ${entry.command} (${whenKey})`);
        seenTriple.add(triple);

        // Matches Rust `test_default_keymaps_have_no_conflicting_or_shadowed_bindings`
        const exactKey = `${norm}\0${whenKey}`;
        if (seenExact.has(exactKey)) {
          assert.equal(
            seenExact.get(exactKey),
            entry.command,
            `${osName}: conflicting binding for '${entry.key}' (when=${whenKey}): '${seenExact.get(exactKey)}' vs '${entry.command}'`,
          );
        } else {
          seenExact.set(exactKey, entry.command);
        }

        const prior = seenChords.get(norm) || [];
        if (entry.when === undefined) {
          for (const prev of prior) {
            assert.equal(
              prev.command,
              entry.command,
              `${osName}: unconditional '${entry.key}' (${entry.command}) shadows earlier '${prev.command}' (when=${prev.when})`,
            );
          }
        }
        prior.push({ when: entry.when, command: entry.command });
        seenChords.set(norm, prior);

        if (!entry.command.startsWith('-')) {
          const parts = norm.split(' ');
          if (parts.length === 1) singleKeys.add(parts[0]);
          else chordPrefixes.add(parts[0]);
        }
      }

      for (const prefix of chordPrefixes) {
        assert.ok(
          !singleKeys.has(prefix),
          `${osName}: chord prefix '${prefix}' collides with a single-key binding`,
        );
      }
    });
  }

  test('critical bugcheck fixes hold on Windows, Linux, and macOS', () => {
    const win = readKeymap('windows');
    const linux = readKeymap('linux');
    const mac = readKeymap('macos');

    const expectedExplorerWhen = 'filesExplorerFocus && foldersViewVisible && !explorerResourceIsRoot && !inputFocus';
    // Item 1: Explorer delete & rename gated on filesExplorerFocus && foldersViewVisible && !explorerResourceIsRoot && !inputFocus
    assert.equal(findBinding(win, 'f2', 'renameFile')?.when, expectedExplorerWhen);
    assert.equal(findBinding(win, 'delete', 'deleteFile')?.when, expectedExplorerWhen);
    assert.equal(findBinding(linux, 'f2', 'renameFile')?.when, expectedExplorerWhen);
    assert.equal(findBinding(linux, 'delete', 'deleteFile')?.when, expectedExplorerWhen);
    assert.equal(findBinding(mac, 'f2', 'renameFile')?.when, expectedExplorerWhen);
    assert.equal(findBinding(mac, 'cmd+backspace', 'deleteFile')?.when, expectedExplorerWhen);

    // Item 4: Ctrl+0 / Cmd+0 -> focusSideBar; Ctrl+Numpad0 / Cmd+Numpad0 -> zoomReset
    for (const [entries, mod] of [[win, 'ctrl'], [linux, 'ctrl'], [mac, 'cmd']]) {
      assert.ok(findBinding(entries, `${mod}+0`, 'workbench.action.focusSideBar'));
      assert.equal(findBinding(entries, `${mod}+0`, 'workbench.action.zoomReset'), undefined);
      assert.ok(findBinding(entries, `${mod}+numpad0`, 'workbench.action.zoomReset'));
    }

    // Item 7: Ctrl+K O / Cmd+K O -> copyEditorToNewWindow
    for (const [entries, mod] of [[win, 'ctrl'], [linux, 'ctrl'], [mac, 'cmd']]) {
      assert.ok(findBinding(entries, `${mod}+k o`, 'workbench.action.copyEditorToNewWindow'));
      assert.equal(findBinding(entries, `${mod}+k o`, 'workbench.action.moveEditorToNewWindow'), undefined);
    }

    // Item 8: Spatial group focus (Left/Right/Above/Below)
    for (const [entries, mod] of [[win, 'ctrl'], [linux, 'ctrl'], [mac, 'cmd']]) {
      assert.ok(findBinding(entries, `${mod}+k ${mod}+left`, 'workbench.action.focusLeftGroup'));
      assert.ok(findBinding(entries, `${mod}+k ${mod}+right`, 'workbench.action.focusRightGroup'));
      assert.ok(findBinding(entries, `${mod}+k ${mod}+up`, 'workbench.action.focusAboveGroup'));
      assert.ok(findBinding(entries, `${mod}+k ${mod}+down`, 'workbench.action.focusBelowGroup'));
      assert.equal(findBinding(entries, `${mod}+k ${mod}+left`, 'workbench.action.focusPreviousGroup'), undefined);
      assert.equal(findBinding(entries, `${mod}+k ${mod}+right`, 'workbench.action.focusNextGroup'), undefined);
    }

    // F6 (focusNextPart before debug.pause) & F11 (toggleFullScreen before debug.stepInto)
    for (const entries of [win, linux, mac]) {
      const nextPartIdx = findIndex(entries, 'f6', 'workbench.action.focusNextPart');
      const pauseIdx = findIndex(entries, 'f6', 'workbench.action.debug.pause');
      assert.ok(nextPartIdx !== -1 && pauseIdx !== -1 && nextPartIdx < pauseIdx);
      assert.equal(entries[nextPartIdx].when, "debugState != 'running'");
      assert.equal(entries[pauseIdx].when, "debugState == 'running'");
      assert.ok(findBinding(entries, 'shift+f6', 'workbench.action.focusPreviousPart'));
      assert.equal(findBinding(entries, 'f11', 'workbench.action.debug.stepInto')?.when, "debugState != 'inactive'");
    }
    for (const entries of [win, linux]) {
      const fsIdx = findIndex(entries, 'f11', 'workbench.action.toggleFullScreen');
      const stepIdx = findIndex(entries, 'f11', 'workbench.action.debug.stepInto');
      assert.ok(fsIdx !== -1 && fsIdx < stepIdx);
    }
  });

  test('all required Medium VS Code default shortcuts are present across Windows, Linux, and macOS', () => {
    const win = readKeymap('windows');
    const linux = readKeymap('linux');
    const mac = readKeymap('macos');

    const winRequired = [
      ['ctrl+k s', 'saveAll'],
      ['ctrl+k ctrl+shift+s', 'workbench.action.files.saveWithoutFormatting'],
      ['f1', 'workbench.action.showCommands'],
      ['ctrl+e', 'workbench.action.quickOpen', '!terminalFocus'],
      ['ctrl+f4', 'workbench.action.closeActiveEditor'],
      ['ctrl+o', 'workbench.action.files.openFile', '!terminalFocus'],
      ['ctrl+k ctrl+o', 'workbench.action.files.openFolder'],
      ['ctrl+k u', 'workbench.action.closeUnmodifiedEditors'],
      ['ctrl+k m', 'workbench.action.editor.changeLanguageMode', '!notebookEditorFocused'],
      ['ctrl+k p', 'workbench.action.files.copyPathOfActiveFile'],
      ['ctrl+k r', 'workbench.action.files.revealActiveFileInWindows'],
      ['shift+alt+c', 'copyFilePath', null],
      ['shift+alt+r', 'revealFileInOS', '!editorFocus'],
      ['ctrl+k ctrl+shift+c', 'copyRelativeFilePath', null],
      ['ctrl+k enter', 'workbench.action.keepEditor'],
      ['ctrl+k shift+enter', 'workbench.action.pinEditor', '!activeEditorIsPinned'],
      ['ctrl+k shift+enter', 'workbench.action.unpinEditor', 'activeEditorIsPinned'],
      ['ctrl+k c', 'workbench.files.action.compareWithClipboard', '!isSessionsWindow'],
      ['ctrl+k d', 'workbench.files.action.compareWithSaved'],
      ['ctrl+k ctrl+i', 'editor.action.showHover', 'editorTextFocus'],
      ['ctrl+k ctrl+l', 'editor.toggleFold', 'editorTextFocus && foldingEnabled'],
      ['ctrl+k ctrl+[', 'editor.foldRecursively', 'editorTextFocus && foldingEnabled'],
      ['ctrl+k ctrl+]', 'editor.unfoldRecursively', 'editorTextFocus && foldingEnabled'],
      ['shift+f11', 'workbench.action.debug.stepOut', "debugState == 'stopped'"],
      ['ctrl+shift+f5', 'workbench.action.debug.restart', 'inDebugMode'],
      ['ctrl+f5', 'workbench.action.debug.run', "debuggersAvailable && debugState != 'initializing'"],
      ['f9', 'editor.debug.action.toggleBreakpoint', 'editorTextFocus'],
      ['ctrl+shift+m', 'workbench.actions.view.problems'],
      ['ctrl+shift+y', 'workbench.debug.action.toggleRepl'],
      ['ctrl+shift+f12', 'editor.action.peekImplementation'],
      ['ctrl+shift+=', 'workbench.action.zoomIn'],
      ['ctrl+numpad_add', 'workbench.action.zoomIn'],
      ['ctrl+shift+-', 'workbench.action.zoomOut'],
      ['ctrl+numpad_subtract', 'workbench.action.zoomOut'],
      ['ctrl+shift+c', 'workbench.action.terminal.copySelection', 'terminalFocus'],
      ['ctrl+shift+v', 'workbench.action.terminal.paste', 'terminalFocus'],
      ['ctrl+v', 'workbench.action.terminal.paste', 'terminalFocus'],
      ['alt+0', 'workbench.action.lastEditorInGroup'],
      ['ctrl+9', 'workbench.action.lastEditorInGroup'],
      ['ctrl+k ctrl+pageup', 'workbench.action.previousEditorInGroup'],
      ['ctrl+k ctrl+pagedown', 'workbench.action.nextEditorInGroup'],
      ['ctrl+shift+pageup', 'workbench.action.moveEditorLeftInGroup'],
      ['ctrl+shift+pagedown', 'workbench.action.moveEditorRightInGroup'],
      ['ctrl+alt+left', 'workbench.action.moveEditorToPreviousGroup'],
      ['ctrl+alt+right', 'workbench.action.moveEditorToNextGroup'],
      ['shift+alt+1', 'workbench.action.moveEditorToFirstGroup'],
      ['shift+alt+9', 'workbench.action.moveEditorToLastGroup'],
      ['ctrl+shift+tab', 'workbench.action.quickOpenLeastRecentlyUsedEditorInGroup', '!activeEditorGroupEmpty'],
      ['ctrl+k ctrl+p', 'workbench.action.showAllEditors'],
      ['ctrl+f2', 'editor.action.changeAll', 'editorTextFocus && !editorReadonly'],
      ['ctrl+shift+r', 'editor.action.refactor', 'editorHasCodeActionsProvider && textInputFocus && !editorReadonly'],
      ['shift+alt+o', 'editor.action.organizeImports', 'editorHasCodeActionsProvider && textInputFocus && !editorReadonly'],
      ['f7', 'editor.action.wordHighlight.next', 'editorTextFocus && hasWordHighlights'],
      ['shift+f7', 'editor.action.wordHighlight.prev', 'editorTextFocus && hasWordHighlights'],
      ['ctrl+m', 'editor.action.toggleTabFocusMode', null],
      ['ctrl+q', 'workbench.action.quickOpenView', null],
      ['shift+f12', 'editor.action.goToReferences', 'editorTextFocus'],
    ];

    for (const [key, command, expectedWhen] of winRequired) {
      const b = findBinding(win, key, command);
      assert.ok(b, `windows.json missing ${key} -> ${command}`);
      if (expectedWhen === null) {
        assert.equal(b.when, undefined, `windows.json ${key} -> ${command} must be unconditional`);
      } else if (expectedWhen !== undefined) {
        assert.equal(b.when, expectedWhen, `windows.json ${key} -> ${command} when mismatch`);
      }
    }

    // Group focus 3..8 and tab index 1..9
    const ordinals = ['Third', 'Fourth', 'Fifth', 'Sixth', 'Seventh', 'Eighth'];
    for (let i = 0; i < ordinals.length; i++) {
      const n = i + 3;
      const cmd = `workbench.action.focus${ordinals[i]}EditorGroup`;
      assert.ok(findBinding(win, `ctrl+${n}`, cmd), `windows missing ctrl+${n}`);
      assert.ok(findBinding(linux, `ctrl+${n}`, cmd), `linux missing ctrl+${n}`);
      assert.ok(findBinding(mac, `cmd+${n}`, cmd), `macos missing cmd+${n}`);
    }
    for (let n = 1; n <= 9; n++) {
      const cmd = `workbench.action.openEditorAtIndex${n}`;
      assert.ok(findBinding(win, `alt+${n}`, cmd), `windows missing alt+${n}`);
      assert.ok(findBinding(linux, `alt+${n}`, cmd), `linux missing alt+${n}`);
      assert.ok(findBinding(mac, `ctrl+${n}`, cmd), `macos missing ctrl+${n}`);
    }

    // Linux platform-specific defaults
    assert.ok(findBinding(linux, 'ctrl+alt+s', 'saveAll'));
    assert.ok(findBinding(linux, 'ctrl+k s', 'workbench.action.files.saveWithoutFormatting'));
    assert.equal(findBinding(linux, 'ctrl+shift+-', 'workbench.action.navigateForward')?.when, 'canNavigateForward');
    assert.equal(findBinding(linux, 'ctrl+shift+-', 'workbench.action.zoomOut'), undefined);
    assert.equal(findBinding(linux, 'ctrl+alt+c', 'copyFilePath')?.when, '!editorFocus');
    assert.equal(findBinding(linux, 'ctrl+k ctrl+alt+c', 'copyFilePath')?.when, 'editorFocus');
    assert.equal(findBinding(linux, 'ctrl+shift+alt+c', 'copyRelativeFilePath')?.when, '!editorFocus');
    assert.equal(findBinding(linux, 'ctrl+k ctrl+shift+alt+c', 'copyRelativeFilePath')?.when, 'editorFocus');
    assert.equal(findBinding(linux, 'ctrl+alt+r', 'revealFileInOS')?.when, '!editorFocus');
    assert.equal(findBinding(linux, 'ctrl+shift+a', 'editor.action.blockComment')?.when, 'editorTextFocus && !editorReadonly');
    assert.equal(findBinding(linux, 'ctrl+shift+c', 'workbench.action.terminal.copySelection')?.when, 'terminalFocus');
    assert.equal(findBinding(linux, 'ctrl+shift+v', 'workbench.action.terminal.paste')?.when, 'terminalFocus');
    assert.equal(findBinding(linux, 'ctrl+m', 'editor.action.toggleTabFocusMode')?.when, undefined);
    assert.ok(findBinding(linux, 'ctrl+k ctrl+p', 'workbench.action.showAllEditors'));

    // macOS platform-specific defaults
    for (const [key, command, expectedWhen] of [
      ['alt+cmd+s', 'saveAll'],
      ['cmd+k s', 'workbench.action.files.saveWithoutFormatting'],
      ['f1', 'workbench.action.showCommands'],
      ['cmd+o', 'workbench.action.files.openFile'],
      ['cmd+k cmd+o', 'workbench.action.files.openFolder'],
      ['cmd+k u', 'workbench.action.closeUnmodifiedEditors'],
      ['cmd+k m', 'workbench.action.editor.changeLanguageMode', '!notebookEditorFocused'],
      ['cmd+k p', 'workbench.action.files.copyPathOfActiveFile'],
      ['cmd+k cmd+p', 'workbench.action.showAllEditors'],
      ['cmd+k r', 'workbench.action.files.revealActiveFileInWindows'],
      ['alt+cmd+c', 'copyFilePath', '!editorFocus'],
      ['cmd+k alt+cmd+c', 'copyFilePath', 'editorFocus'],
      ['shift+alt+cmd+c', 'copyRelativeFilePath', '!editorFocus'],
      ['cmd+k shift+alt+cmd+c', 'copyRelativeFilePath', 'editorFocus'],
      ['alt+cmd+r', 'revealFileInOS', '!editorFocus'],
      ['cmd+k enter', 'workbench.action.keepEditor'],
      ['cmd+k shift+enter', 'workbench.action.pinEditor', '!activeEditorIsPinned'],
      ['cmd+k shift+enter', 'workbench.action.unpinEditor', 'activeEditorIsPinned'],
      ['cmd+9', 'workbench.action.lastEditorInGroup'],
      ['cmd+k alt+cmd+left', 'workbench.action.previousEditorInGroup'],
      ['cmd+k alt+cmd+right', 'workbench.action.nextEditorInGroup'],
      ['cmd+k shift+cmd+left', 'workbench.action.moveEditorLeftInGroup'],
      ['cmd+k shift+cmd+right', 'workbench.action.moveEditorRightInGroup'],
      ['ctrl+cmd+left', 'workbench.action.moveEditorToPreviousGroup'],
      ['ctrl+cmd+right', 'workbench.action.moveEditorToNextGroup'],
      ['ctrl+cmd+1', 'workbench.action.moveEditorToFirstGroup'],
      ['ctrl+cmd+9', 'workbench.action.moveEditorToLastGroup'],
      ['ctrl+shift+tab', 'workbench.action.quickOpenLeastRecentlyUsedEditorInGroup', '!activeEditorGroupEmpty'],
      ['cmd+f2', 'editor.action.changeAll', 'editorTextFocus && !editorReadonly'],
      ['ctrl+shift+r', 'editor.action.refactor', 'editorHasCodeActionsProvider && textInputFocus && !editorReadonly'],
      ['shift+alt+o', 'editor.action.organizeImports', 'editorHasCodeActionsProvider && textInputFocus && !editorReadonly'],
      ['f7', 'editor.action.wordHighlight.next', 'editorTextFocus && hasWordHighlights'],
      ['shift+f7', 'editor.action.wordHighlight.prev', 'editorTextFocus && hasWordHighlights'],
      ['ctrl+m', '-editor.action.toggleTabFocusMode'],
      ['ctrl+shift+m', 'editor.action.toggleTabFocusMode'],
      ['shift+cmd+m', 'workbench.actions.view.problems'],
      ['shift+cmd+y', 'workbench.debug.action.toggleRepl'],
      ['shift+cmd+f12', 'editor.action.peekImplementation'],
      ['shift+cmd+f5', 'workbench.action.debug.restart', 'inDebugMode'],
      ['ctrl+f5', 'workbench.action.debug.run', "debuggersAvailable && debugState != 'initializing'"],
      ['shift+f11', 'workbench.action.debug.stepOut', "debugState == 'stopped'"],
      ['f9', 'editor.debug.action.toggleBreakpoint', 'editorTextFocus'],
      ['cmd+c', 'workbench.action.terminal.copySelection', 'terminalFocus'],
      ['cmd+v', 'workbench.action.terminal.paste', 'terminalFocus'],
      ['cmd+numpad_add', 'workbench.action.zoomIn'],
      ['shift+cmd+=', 'workbench.action.zoomIn'],
      ['cmd+numpad_subtract', 'workbench.action.zoomOut'],
      ['shift+cmd+-', 'workbench.action.zoomOut'],
      ['cmd+k c', 'workbench.files.action.compareWithClipboard', '!isSessionsWindow'],
      ['cmd+k d', 'workbench.files.action.compareWithSaved'],
    ]) {
      const b = findBinding(mac, key, command);
      assert.ok(b, `macos.json missing ${key} -> ${command}`);
      if (expectedWhen !== undefined) {
        assert.equal(b.when, expectedWhen, `macos.json ${key} -> ${command} when mismatch`);
      }
    }
  });

  test('terminal guards, editor picker navigation, pin toggle, and workbench/editor defaults across all 3 OS', () => {
    const win = readKeymap('windows');
    const linux = readKeymap('linux');
    const mac = readKeymap('macos');

    // Terminal focus guards on plain ctrl+<letter> bindings (only skip-shell commands stay unguarded)
    const skipShellPlainCtrl = new Set([
      'workbench.action.quickOpen',
      'workbench.action.togglePanel',
      'editor.action.toggleTabFocusMode',
      'workbench.action.quickOpenView',
    ]);
    const focusGuardRe = /(!?terminalFocus|editorTextFocus|editorFocus|textInputFocus)/;
    for (const [osName, entries] of [['windows', win], ['linux', linux], ['macos', mac]]) {
      for (const e of entries) {
        if (e.command.startsWith('-')) continue;
        if (/^ctrl\+[a-z]$/i.test(e.key) && !skipShellPlainCtrl.has(e.command)) {
          assert.ok(
            focusGuardRe.test(e.when || ''),
            `${osName}.json plain ${e.key} (${e.command}) must guard against terminalFocus`,
          );
        }
      }
    }
    for (const [osName, entries] of [['windows', win], ['linux', linux]]) {
      for (const [key, cmd] of [
        ['ctrl+b', 'workbench.action.toggleSidebarVisibility'],
        ['ctrl+s', 'workbench.action.files.save'],
        ['ctrl+w', 'workbench.action.closeActiveEditor'],
        ['ctrl+z', 'undo'],
        ['ctrl+y', 'redo'],
        ['ctrl+g', 'workbench.action.gotoLine'],
      ]) {
        assert.equal(findBinding(entries, key, cmd)?.when, '!terminalFocus', `${osName}: ${key} -> ${cmd}`);
      }
      assert.equal(findBinding(entries, 'ctrl+p', 'workbench.action.quickOpen')?.when, undefined);
      assert.equal(findBinding(entries, 'ctrl+j', 'workbench.action.togglePanel')?.when, undefined);
      assert.equal(findBinding(entries, 'ctrl+m', 'editor.action.toggleTabFocusMode')?.when, undefined);
    }
    assert.equal(findBinding(win, 'ctrl+q', 'workbench.action.quickOpenView')?.when, undefined);
    assert.equal(findBinding(mac, 'ctrl+q', 'workbench.action.quickOpenView')?.when, undefined);
    assert.equal(findBinding(mac, 'ctrl+g', 'workbench.action.gotoLine')?.when, '!terminalFocus');

    // MRU editor picker navigation ordered after open-picker bindings on all 3 OS
    for (const [osName, entries] of [['windows', win], ['linux', linux], ['macos', mac]]) {
      const openNext = findIndex(entries, 'ctrl+tab', 'workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup');
      const navNext = findIndex(entries, 'ctrl+tab', 'workbench.action.quickOpenNavigateNextInEditorPicker');
      assert.ok(openNext !== -1 && navNext !== -1 && openNext < navNext, `${osName}: ctrl+tab picker ordering`);
      assert.equal(entries[navNext].when, 'inEditorsPicker && inQuickOpen');

      const openPrev = findIndex(entries, 'ctrl+shift+tab', 'workbench.action.quickOpenLeastRecentlyUsedEditorInGroup');
      const navPrev = findIndex(entries, 'ctrl+shift+tab', 'workbench.action.quickOpenNavigatePreviousInEditorPicker');
      assert.ok(openPrev !== -1 && navPrev !== -1 && openPrev < navPrev, `${osName}: ctrl+shift+tab picker ordering`);
      assert.equal(entries[navPrev].when, 'inEditorsPicker && inQuickOpen');
    }

    const suggestWhen = 'editorHasCompletionItemProvider && textInputFocus && !editorReadonly && !suggestWidgetVisible';
    const explorerWhen = 'filesExplorerFocus && foldersViewVisible && !explorerResourceIsRoot && !inputFocus';
    const stageRangesWhen = "editorTextFocus && !operationInProgress && resourceScheme == 'file'";
    const unstageRangesWhen = "editorTextFocus && isInDiffEditor && isInDiffRightEditor && !operationInProgress && resourceScheme == 'git'";
    const revertRangesWhen = "editorTextFocus && !operationInProgress && resourceScheme == 'file'";
    const anchorSetWhen = 'editorTextFocus && selectionAnchorSet';
    const editorChangeWhen = "editorTextFocus && !textCompareEditorActive && quickDiffDecorationCount != '0'";

    for (const [osName, entries, isMac] of [['windows', win, false], ['linux', linux, false], ['macos', mac, true]]) {
      const m = isMac ? 'cmd' : 'ctrl';
      const expected = [
        [`${m}+k shift+enter`, 'workbench.action.pinEditor', '!activeEditorIsPinned'],
        [`${m}+k shift+enter`, 'workbench.action.unpinEditor', 'activeEditorIsPinned'],
        [isMac ? 'shift+cmd+w' : 'ctrl+shift+w', 'workbench.action.closeWindow', null],
        [`${m}+k ${m}+q`, 'workbench.action.navigateToLastEditLocation', null],
        [`${m}+k f`, 'workbench.action.closeFolder', 'workspaceFolderCount > 0 && !isSessionsWindow'],
        ['ctrl+space', 'editor.action.triggerSuggest', suggestWhen],
        [`${m}+i`, 'editor.action.triggerSuggest', suggestWhen],
        [isMac ? 'shift+cmd+f2' : 'ctrl+shift+f2', 'editor.action.linkedEditing', 'editorHasRenameProvider && editorTextFocus && !editorReadonly'],
        [`${m}+k ${m}+\\`, 'workbench.action.splitEditorOrthogonal', null],
        [isMac ? 'cmd+k alt+cmd+s' : 'ctrl+k ctrl+alt+s', 'git.stageSelectedRanges', stageRangesWhen],
        [`${m}+k ${m}+n`, 'git.unstageSelectedRanges', unstageRangesWhen],
        [`${m}+k ${m}+r`, 'workbench.action.keybindingsReference', null],
        [`${m}+k ${m}+r`, 'git.revertSelectedRanges', revertRangesWhen],
        [isMac ? 'alt+cmd+backspace' : 'shift+delete', 'deleteFile', explorerWhen],
        [`${m}+k ${m}+m`, 'workbench.action.toggleMaximizeEditorGroup', null],
        [`${m}+k =`, 'workbench.action.evenEditorWidths', null],
        [isMac ? 'cmd+k shift+cmd+w' : 'ctrl+k ctrl+shift+w', 'workbench.action.closeAllGroups', null],
        [isMac ? 'alt+cmd+0' : 'shift+alt+0', 'workbench.action.toggleEditorGroupLayout', null],
        [`${m}+k left`, 'workbench.action.moveActiveEditorGroupLeft', null],
        [`${m}+k right`, 'workbench.action.moveActiveEditorGroupRight', null],
        [`${m}+k up`, 'workbench.action.moveActiveEditorGroupUp', null],
        [`${m}+k down`, 'workbench.action.moveActiveEditorGroupDown', null],
        [`${m}+f3`, 'editor.action.nextSelectionMatchFindAction', 'editorFocus'],
        [isMac ? 'shift+cmd+f3' : 'ctrl+shift+f3', 'editor.action.previousSelectionMatchFindAction', 'editorFocus'],
        ['shift+f10', 'editor.action.showContextMenu', 'textInputFocus'],
        [isMac ? 'shift+cmd+,' : 'ctrl+shift+,', 'editor.action.inPlaceReplace.up', 'editorTextFocus && !editorReadonly'],
        [isMac ? 'shift+cmd+.' : 'ctrl+shift+.', 'editor.action.inPlaceReplace.down', 'editorTextFocus && !editorReadonly'],
        [isMac ? 'shift+cmd+.' : 'ctrl+shift+.', 'breadcrumbs.focusAndSelect', 'breadcrumbsPossible && breadcrumbsVisible'],
        [isMac ? 'shift+cmd+.' : 'ctrl+shift+.', 'breadcrumbs.toggleToOn', '!config.breadcrumbs.enabled'],
        [`${m}+k ${m}+l`, 'editor.toggleFold', 'editorTextFocus && foldingEnabled'],
        [isMac ? 'cmd+k shift+cmd+l' : 'ctrl+k ctrl+shift+l', 'editor.toggleFoldRecursively', 'editorTextFocus && foldingEnabled'],
        [`${m}+k ${m}+-`, 'editor.foldAllExcept', 'editorTextFocus && foldingEnabled'],
        [`${m}+k ${m}+=`, 'editor.unfoldAllExcept', 'editorTextFocus && foldingEnabled'],
        [`${m}+k ${m}+b`, 'editor.action.setSelectionAnchor', 'editorTextFocus'],
        [`${m}+k ${m}+k`, 'editor.action.selectFromAnchorToCursor', anchorSetWhen],
        ['escape', 'editor.action.cancelSelectionAnchor', anchorSetWhen],
        ['escape', 'closeAccessibleDiffViewer', 'accessibleDiffViewerVisible'],
        ['f7', 'editor.action.accessibleDiffViewer.next', 'isInDiffEditor'],
        ['shift+f7', 'editor.action.accessibleDiffViewer.prev', 'isInDiffEditor'],
        ['alt+f5', 'workbench.action.compareEditor.nextChange', 'textCompareEditorVisible'],
        ['shift+alt+f5', 'workbench.action.compareEditor.previousChange', 'textCompareEditorVisible'],
        ['alt+f5', 'workbench.action.editor.nextChange', editorChangeWhen],
        ['shift+alt+f5', 'workbench.action.editor.previousChange', editorChangeWhen],
        [`${m}+k f12`, 'editor.action.revealDefinitionAside', 'editorHasDefinitionProvider && editorTextFocus && !isInEmbeddedEditor'],
        [isMac ? 'shift+cmd+j' : 'ctrl+shift+j', 'workbench.action.search.toggleQueryDetails', 'inSearchEditor || searchViewletFocus'],
        [`${m}+k e`, 'workbench.files.action.focusOpenEditorsView', null],
      ];
      for (const [key, cmd, expectedWhen] of expected) {
        const b = findBinding(entries, key, cmd);
        assert.ok(b, `${osName}.json missing ${key} -> ${cmd}`);
        if (expectedWhen === null) {
          assert.equal(b.when, undefined, `${osName}.json ${key} -> ${cmd} must be unconditional`);
        } else {
          assert.equal(b.when, expectedWhen, `${osName}.json ${key} -> ${cmd} when mismatch`);
        }
      }
      assert.equal(findBinding(entries, `${m}+k ${m}+\\`, 'workbench.action.splitEditorDown'), undefined);
      assert.equal(
        entries.find((e) => e.command === 'editor.action.goToSelectionAnchor'),
        undefined,
        `${osName}.json: editor.action.goToSelectionAnchor is unbound by default in VS Code`,
      );

      // Unconditional keybindingsReference must precede conditional git.revertSelectedRanges
      const refIdx = findIndex(entries, `${m}+k ${m}+r`, 'workbench.action.keybindingsReference');
      const revertIdx = findIndex(entries, `${m}+k ${m}+r`, 'git.revertSelectedRanges');
      assert.ok(refIdx !== -1 && revertIdx !== -1 && refIdx < revertIdx, `${osName}: keybindingsReference/revertSelectedRanges ordering`);

      // editor.action.inPlaceReplace.down (EditorContrib) must precede breadcrumbs.{focusAndSelect,toggleToOn} (WorkbenchContrib) so later-wins matches VS Code
      const bcKey = isMac ? 'shift+cmd+.' : 'ctrl+shift+.';
      const bcIdx = findIndex(entries, bcKey, 'breadcrumbs.focusAndSelect');
      const toggleToOnIdx = findIndex(entries, bcKey, 'breadcrumbs.toggleToOn');
      const replaceDownIdx = findIndex(entries, bcKey, 'editor.action.inPlaceReplace.down');
      assert.ok(replaceDownIdx !== -1 && bcIdx !== -1 && replaceDownIdx < bcIdx, `${osName}: inPlaceReplace.down/breadcrumbs.focusAndSelect ordering`);
      assert.ok(toggleToOnIdx !== -1 && replaceDownIdx < toggleToOnIdx, `${osName}: inPlaceReplace.down/breadcrumbs.toggleToOn ordering`);

      // f7/shift+f7 must NOT be bound to compareEditor.{next,previous}Change; instead accessibleDiffViewer.{next,prev}
      // follow wordHighlight.{next,prev}, and closeAccessibleDiffViewer follows cancelSelectionAnchor on escape.
      assert.equal(findBinding(entries, 'f7', 'workbench.action.compareEditor.nextChange'), undefined, `${osName}: f7 must not bind compareEditor.nextChange`);
      assert.equal(findBinding(entries, 'shift+f7', 'workbench.action.compareEditor.previousChange'), undefined, `${osName}: shift+f7 must not bind compareEditor.previousChange`);
      const whNextIdx = findIndex(entries, 'f7', 'editor.action.wordHighlight.next');
      const accNextIdx = findIndex(entries, 'f7', 'editor.action.accessibleDiffViewer.next');
      assert.ok(whNextIdx !== -1 && accNextIdx !== -1 && whNextIdx < accNextIdx, `${osName}: f7 wordHighlight/accessibleDiffViewer ordering`);
      const whPrevIdx = findIndex(entries, 'shift+f7', 'editor.action.wordHighlight.prev');
      const accPrevIdx = findIndex(entries, 'shift+f7', 'editor.action.accessibleDiffViewer.prev');
      assert.ok(whPrevIdx !== -1 && accPrevIdx !== -1 && whPrevIdx < accPrevIdx, `${osName}: shift+f7 wordHighlight/accessibleDiffViewer ordering`);
      const cancelAnchorIdx = findIndex(entries, 'escape', 'editor.action.cancelSelectionAnchor');
      const closeAccIdx = findIndex(entries, 'escape', 'closeAccessibleDiffViewer');
      assert.ok(cancelAnchorIdx !== -1 && closeAccIdx !== -1 && cancelAnchorIdx < closeAccIdx, `${osName}: escape cancelSelectionAnchor/closeAccessibleDiffViewer ordering`);

      // compareEditor.{next,previous}Change must precede editor.{next,previous}Change on alt+f5/shift+alt+f5
      const cmpNextIdx = findIndex(entries, 'alt+f5', 'workbench.action.compareEditor.nextChange');
      const edNextIdx = findIndex(entries, 'alt+f5', 'workbench.action.editor.nextChange');
      assert.ok(cmpNextIdx !== -1 && edNextIdx !== -1 && cmpNextIdx < edNextIdx, `${osName}: alt+f5 compareEditor/editor ordering`);
      const cmpPrevIdx = findIndex(entries, 'shift+alt+f5', 'workbench.action.compareEditor.previousChange');
      const edPrevIdx = findIndex(entries, 'shift+alt+f5', 'workbench.action.editor.previousChange');
      assert.ok(cmpPrevIdx !== -1 && edPrevIdx !== -1 && cmpPrevIdx < edPrevIdx, `${osName}: shift+alt+f5 compareEditor/editor ordering`);
    }
  });

  test('layered precedence and context evaluation match runtime resolution rules', () => {
    function evalWhen(when, ctx) {
      if (!when) return true;
      return when.split('||').some((disj) => disj.split('&&').every((raw) => {
        const atom = raw.trim();
        let m;
        if ((m = atom.match(/^([A-Za-z_][\w.:-]*)\s*==\s*'([^']*)'$/))) {
          const v = ctx[m[1]];
          return v !== undefined && v !== null && String(v) === m[2];
        }
        if ((m = atom.match(/^([A-Za-z_][\w.:-]*)\s*!=\s*'([^']*)'$/))) {
          const v = ctx[m[1]];
          return v === undefined || v === null || String(v) !== m[2];
        }
        if ((m = atom.match(/^([A-Za-z_][\w.:-]*)\s*>\s*(-?\d+(?:\.\d+)?)$/))) {
          return typeof ctx[m[1]] === 'number' && ctx[m[1]] > Number(m[2]);
        }
        if (atom.startsWith('!')) return !ctx[atom.slice(1).trim()];
        return Boolean(ctx[atom]);
      }));
    }
    function compile(entries) {
      const active = [];
      for (const e of entries) {
        const norm = gen.normalize(e.key);
        if (e.command.startsWith('-')) {
          const target = e.command.slice(1);
          for (let i = active.length - 1; i >= 0; i--) {
            if (active[i].norm === norm && active[i].command === target) active.splice(i, 1);
          }
        } else {
          active.push({ ...e, norm });
        }
      }
      return active;
    }
    function resolve(compiled, key, ctx = {}) {
      const norm = gen.normalize(key);
      for (let i = compiled.length - 1; i >= 0; i--) {
        if (compiled[i].norm === norm && evalWhen(compiled[i].when, ctx)) return compiled[i].command;
      }
      return null;
    }

    const win = compile(readKeymap('windows'));
    const macLayered = compile([...readKeymap('linux'), ...readKeymap('macos')]);

    // Typing Delete / F2 in Search or SCM commit box (sideBarFocus=true, inputFocus=true) must NOT trigger Explorer ops
    assert.equal(resolve(win, 'delete', { sideBarFocus: true, inputFocus: true }), null);
    assert.equal(resolve(win, 'f2', { sideBarFocus: true, inputFocus: true }), null);
    assert.equal(resolve(win, 'delete', { filesExplorerFocus: true, foldersViewVisible: true, inputFocus: true }), null);
    assert.equal(resolve(win, 'delete', { filesExplorerFocus: true, foldersViewVisible: true, explorerResourceIsRoot: true }), null);
    assert.equal(resolve(win, 'delete', { filesExplorerFocus: true, foldersViewVisible: true }), 'deleteFile');
    assert.equal(resolve(win, 'f2', { filesExplorerFocus: true, foldersViewVisible: true }), 'renameFile');
    assert.equal(resolve(win, 'f2', { editorTextFocus: true, editorHasRenameProvider: true }), 'editor.action.rename');

    // F6 / F11 debug vs workbench resolution
    assert.equal(resolve(win, 'f6', { debugState: 'inactive' }), 'workbench.action.focusNextPart');
    assert.equal(resolve(win, 'f6', { debugState: 'stopped' }), 'workbench.action.focusNextPart');
    assert.equal(resolve(win, 'f6', { debugState: 'running' }), 'workbench.action.debug.pause');
    assert.equal(resolve(win, 'f11', { debugState: 'inactive' }), 'workbench.action.toggleFullScreen');
    assert.equal(resolve(win, 'f11', { debugState: 'stopped' }), 'workbench.action.debug.stepInto');

    // Terminal guards on Windows
    assert.equal(resolve(win, 'ctrl+v', { terminalFocus: true }), 'workbench.action.terminal.paste');
    assert.equal(resolve(win, 'ctrl+v', { terminalFocus: false }), null);
    for (const key of ['ctrl+b', 'ctrl+s', 'ctrl+w', 'ctrl+z', 'ctrl+y', 'ctrl+g', 'ctrl+o', 'ctrl+e']) {
      assert.equal(resolve(win, key, { terminalFocus: true }), null, `win ${key} must yield to terminal`);
    }
    assert.equal(resolve(win, 'ctrl+s', { terminalFocus: false }), 'workbench.action.files.save');
    assert.equal(resolve(win, 'ctrl+p', { terminalFocus: true }), 'workbench.action.quickOpen');
    assert.equal(resolve(win, 'ctrl+j', { terminalFocus: true }), 'workbench.action.togglePanel');
    assert.equal(resolve(win, 'ctrl+m', { terminalFocus: true }), 'editor.action.toggleTabFocusMode');
    assert.equal(resolve(win, 'ctrl+m', { terminalFocus: false }), 'editor.action.toggleTabFocusMode');
    assert.equal(resolve(win, 'ctrl+q', { terminalFocus: true }), 'workbench.action.quickOpenView');
    assert.equal(resolve(win, 'ctrl+q', { terminalFocus: false }), 'workbench.action.quickOpenView');

    // Ctrl+Tab MRU editor picker navigation precedence
    assert.equal(resolve(win, 'ctrl+tab', { activeEditorGroupEmpty: false }), 'workbench.action.quickOpenPreviousRecentlyUsedEditorInGroup');
    assert.equal(resolve(win, 'ctrl+tab', { activeEditorGroupEmpty: false, inEditorsPicker: true, inQuickOpen: true }), 'workbench.action.quickOpenNavigateNextInEditorPicker');
    assert.equal(resolve(win, 'ctrl+shift+tab', { activeEditorGroupEmpty: false }), 'workbench.action.quickOpenLeastRecentlyUsedEditorInGroup');
    assert.equal(resolve(win, 'ctrl+shift+tab', { activeEditorGroupEmpty: false, inEditorsPicker: true, inQuickOpen: true }), 'workbench.action.quickOpenNavigatePreviousInEditorPicker');

    // Pin/unpin toggle
    assert.equal(resolve(win, 'ctrl+k shift+enter', { activeEditorIsPinned: false }), 'workbench.action.pinEditor');
    assert.equal(resolve(win, 'ctrl+k shift+enter', { activeEditorIsPinned: true }), 'workbench.action.unpinEditor');

    // Keybindings reference vs git selected-range commands (normal file editors and diff editors)
    assert.equal(resolve(win, 'ctrl+k ctrl+r', { editorTextFocus: true, resourceScheme: 'file' }), 'git.revertSelectedRanges');
    assert.equal(resolve(win, 'ctrl+k ctrl+r', { editorTextFocus: true, isInDiffEditor: true, resourceScheme: 'file' }), 'git.revertSelectedRanges');
    assert.equal(resolve(win, 'ctrl+k ctrl+r', { editorTextFocus: true, resourceScheme: 'file', operationInProgress: true }), 'workbench.action.keybindingsReference');
    assert.equal(resolve(win, 'ctrl+k ctrl+r', { editorTextFocus: true, resourceScheme: 'untitled' }), 'workbench.action.keybindingsReference');
    assert.equal(resolve(win, 'ctrl+k ctrl+r', { editorTextFocus: false, resourceScheme: 'file' }), 'workbench.action.keybindingsReference');
    assert.equal(resolve(win, 'ctrl+k ctrl+r', { editorTextFocus: true, isInDiffEditor: true, resourceScheme: 'git' }), 'workbench.action.keybindingsReference');
    assert.equal(resolve(win, 'ctrl+k ctrl+alt+s', { editorTextFocus: true, resourceScheme: 'file' }), 'git.stageSelectedRanges');
    assert.equal(resolve(win, 'ctrl+k ctrl+alt+s', { editorTextFocus: true, resourceScheme: 'file', operationInProgress: true }), null);
    assert.equal(resolve(win, 'ctrl+k ctrl+alt+s', { editorTextFocus: true, resourceScheme: 'untitled' }), null);
    assert.equal(resolve(win, 'ctrl+k ctrl+n', { editorTextFocus: true, isInDiffEditor: true, isInDiffRightEditor: true, resourceScheme: 'git' }), 'git.unstageSelectedRanges');
    assert.equal(resolve(win, 'ctrl+k ctrl+n', { editorTextFocus: true, isInDiffEditor: true, isInDiffRightEditor: false, resourceScheme: 'git' }), null);
    assert.equal(resolve(win, 'ctrl+k ctrl+n', { editorTextFocus: true, isInDiffEditor: true, isInDiffRightEditor: true, resourceScheme: 'file' }), null);
    assert.equal(resolve(win, 'ctrl+k ctrl+n', { editorTextFocus: true, isInDiffEditor: true, isInDiffRightEditor: true, resourceScheme: 'git', operationInProgress: true }), null);

    // breadcrumbs.focusAndSelect / breadcrumbs.toggleToOn (WorkbenchContrib) vs editor.action.inPlaceReplace.down (EditorContrib)
    assert.equal(resolve(win, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': true, breadcrumbsPossible: true, breadcrumbsVisible: true, editorTextFocus: true, editorReadonly: false }), 'breadcrumbs.focusAndSelect');
    assert.equal(resolve(win, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': true, breadcrumbsPossible: true, breadcrumbsVisible: true, editorTextFocus: true, editorReadonly: true }), 'breadcrumbs.focusAndSelect');
    assert.equal(resolve(win, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': true, breadcrumbsPossible: true, breadcrumbsVisible: true, editorTextFocus: false }), 'breadcrumbs.focusAndSelect');
    assert.equal(resolve(win, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': false, breadcrumbsPossible: true, breadcrumbsVisible: false, editorTextFocus: true, editorReadonly: false }), 'breadcrumbs.toggleToOn');
    assert.equal(resolve(win, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': false, breadcrumbsPossible: false, breadcrumbsVisible: false, editorTextFocus: false }), 'breadcrumbs.toggleToOn');
    assert.equal(resolve(win, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': true, breadcrumbsPossible: false, breadcrumbsVisible: false, editorTextFocus: true, editorReadonly: false }), 'editor.action.inPlaceReplace.down');
    assert.equal(resolve(win, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': true, breadcrumbsPossible: false, breadcrumbsVisible: false, editorTextFocus: false }), null);

    // Selection anchor shortcuts gated on editorTextFocus / selectionAnchorSet
    assert.equal(resolve(win, 'ctrl+k ctrl+b', { editorTextFocus: true }), 'editor.action.setSelectionAnchor');
    assert.equal(resolve(win, 'ctrl+k ctrl+k', { editorTextFocus: true, selectionAnchorSet: false }), null);
    assert.equal(resolve(win, 'ctrl+k ctrl+k', { editorTextFocus: true, selectionAnchorSet: true }), 'editor.action.selectFromAnchorToCursor');
    assert.equal(resolve(win, 'escape', { editorTextFocus: true, selectionAnchorSet: false }), null);
    assert.equal(resolve(win, 'escape', { editorTextFocus: false, selectionAnchorSet: true }), null);
    assert.equal(resolve(win, 'escape', { editorTextFocus: true, selectionAnchorSet: true }), 'editor.action.cancelSelectionAnchor');
    assert.equal(resolve(win, 'escape', { editorTextFocus: true, selectionAnchorSet: true, accessibleDiffViewerVisible: true }), 'closeAccessibleDiffViewer');
    assert.equal(resolve(win, 'escape', { editorTextFocus: false, accessibleDiffViewerVisible: true }), 'closeAccessibleDiffViewer');

    // Change navigation: alt+f5/shift+alt+f5 in diff editors and normal modified editors;
    // f7/shift+f7 open Accessible Diff Viewer in diff editors and keep word highlights outside diff editors
    assert.equal(resolve(win, 'alt+f5', { textCompareEditorVisible: false, editorTextFocus: true, textCompareEditorActive: false, quickDiffDecorationCount: 0 }), null);
    assert.equal(resolve(win, 'alt+f5', { textCompareEditorVisible: false, editorTextFocus: true, textCompareEditorActive: false, quickDiffDecorationCount: '0' }), null);
    assert.equal(resolve(win, 'alt+f5', { textCompareEditorVisible: false, editorTextFocus: true, textCompareEditorActive: false, quickDiffDecorationCount: 2 }), 'workbench.action.editor.nextChange');
    assert.equal(resolve(win, 'shift+alt+f5', { textCompareEditorVisible: false, editorTextFocus: true, textCompareEditorActive: false, quickDiffDecorationCount: '2' }), 'workbench.action.editor.previousChange');
    assert.equal(resolve(win, 'alt+f5', { textCompareEditorVisible: true, textCompareEditorActive: true, editorTextFocus: true, quickDiffDecorationCount: 2 }), 'workbench.action.compareEditor.nextChange');
    assert.equal(resolve(win, 'shift+alt+f5', { textCompareEditorVisible: true, textCompareEditorActive: true, editorTextFocus: true, quickDiffDecorationCount: 2 }), 'workbench.action.compareEditor.previousChange');
    assert.equal(resolve(win, 'alt+f5', { textCompareEditorVisible: true, textCompareEditorActive: false, editorTextFocus: true, quickDiffDecorationCount: 2 }), 'workbench.action.editor.nextChange');
    assert.equal(resolve(win, 'alt+f5', { textCompareEditorVisible: true, textCompareEditorActive: false, editorTextFocus: false, quickDiffDecorationCount: 0 }), 'workbench.action.compareEditor.nextChange');
    assert.equal(resolve(win, 'f7', { editorTextFocus: true, hasWordHighlights: true, isInDiffEditor: false }), 'editor.action.wordHighlight.next');
    assert.equal(resolve(win, 'f7', { editorTextFocus: true, hasWordHighlights: false, isInDiffEditor: false }), null);
    assert.equal(resolve(win, 'f7', { editorTextFocus: true, hasWordHighlights: true, isInDiffEditor: true }), 'editor.action.accessibleDiffViewer.next');
    assert.equal(resolve(win, 'f7', { editorTextFocus: true, hasWordHighlights: false, isInDiffEditor: true }), 'editor.action.accessibleDiffViewer.next');
    assert.equal(resolve(win, 'shift+f7', { editorTextFocus: true, hasWordHighlights: true, isInDiffEditor: false }), 'editor.action.wordHighlight.prev');
    assert.equal(resolve(win, 'shift+f7', { editorTextFocus: true, hasWordHighlights: true, isInDiffEditor: true }), 'editor.action.accessibleDiffViewer.prev');
    assert.equal(resolve(win, 'shift+f7', { editorTextFocus: true, hasWordHighlights: false, isInDiffEditor: true }), 'editor.action.accessibleDiffViewer.prev');

    // Close folder, permanent delete, and search query details context gating
    assert.equal(resolve(win, 'ctrl+k f', { workspaceFolderCount: 0 }), null);
    assert.equal(resolve(win, 'ctrl+k f', { workspaceFolderCount: 1 }), 'workbench.action.closeFolder');
    assert.equal(resolve(win, 'shift+delete', { filesExplorerFocus: true, foldersViewVisible: true, inputFocus: true }), null);
    assert.equal(resolve(win, 'shift+delete', { filesExplorerFocus: true, foldersViewVisible: true, explorerResourceIsRoot: true }), null);
    assert.equal(resolve(win, 'shift+delete', { filesExplorerFocus: true, foldersViewVisible: true }), 'deleteFile');
    assert.equal(resolve(win, 'ctrl+shift+j', { editorTextFocus: true }), null);
    assert.equal(resolve(win, 'ctrl+shift+j', { searchViewletFocus: true }), 'workbench.action.search.toggleQueryDetails');
    assert.equal(resolve(win, 'ctrl+shift+j', { inSearchEditor: true }), 'workbench.action.search.toggleQueryDetails');

    // Copy path / relative path on Windows work both in and outside the editor
    assert.equal(resolve(win, 'shift+alt+c', { editorFocus: false }), 'copyFilePath');
    assert.equal(resolve(win, 'shift+alt+c', { editorFocus: true }), 'copyFilePath');
    assert.equal(resolve(win, 'ctrl+k ctrl+shift+c', { editorFocus: false }), 'copyRelativeFilePath');
    assert.equal(resolve(win, 'ctrl+k ctrl+shift+c', { editorFocus: true }), 'copyRelativeFilePath');

    // macOS layered over Linux
    assert.equal(resolve(macLayered, 'cmd+0'), 'workbench.action.focusSideBar');
    assert.equal(resolve(macLayered, 'cmd+numpad0'), 'workbench.action.zoomReset');
    assert.equal(resolve(macLayered, 'cmd+backspace', { sideBarFocus: true, inputFocus: true }), null);
    assert.equal(resolve(macLayered, 'delete', { sideBarFocus: true, inputFocus: true }), null);
    assert.equal(resolve(macLayered, 'cmd+backspace', { filesExplorerFocus: true, foldersViewVisible: true }), 'deleteFile');
    assert.equal(resolve(macLayered, 'ctrl+1'), 'workbench.action.openEditorAtIndex1');
    assert.equal(resolve(macLayered, 'cmd+1'), 'workbench.action.focusFirstEditorGroup');
    assert.equal(resolve(macLayered, 'cmd+9'), 'workbench.action.lastEditorInGroup');
    assert.equal(resolve(macLayered, 'ctrl+m'), null);
    assert.equal(resolve(macLayered, 'ctrl+shift+m'), 'editor.action.toggleTabFocusMode');
    assert.equal(resolve(macLayered, 'ctrl+q', { terminalFocus: true }), 'workbench.action.quickOpenView');
    assert.equal(resolve(macLayered, 'shift+cmd+m'), 'workbench.actions.view.problems');
    assert.equal(resolve(macLayered, 'ctrl+-', { canNavigateBack: false }), null);
    assert.equal(resolve(macLayered, 'ctrl+-', { canNavigateBack: true }), 'workbench.action.navigateBack');
    assert.equal(resolve(macLayered, 'f6', { debugState: 'inactive' }), 'workbench.action.focusNextPart');
    assert.equal(resolve(macLayered, 'f6', { debugState: 'running' }), 'workbench.action.debug.pause');
    assert.equal(resolve(macLayered, 'ctrl+g', { terminalFocus: true }), null);
    assert.equal(resolve(macLayered, 'ctrl+z', { terminalFocus: true }), null);
    assert.equal(resolve(macLayered, 'ctrl+tab', { activeEditorGroupEmpty: false, inEditorsPicker: true, inQuickOpen: true }), 'workbench.action.quickOpenNavigateNextInEditorPicker');
    assert.equal(resolve(macLayered, 'ctrl+shift+tab', { activeEditorGroupEmpty: false, inEditorsPicker: true, inQuickOpen: true }), 'workbench.action.quickOpenNavigatePreviousInEditorPicker');
    assert.equal(resolve(macLayered, 'cmd+k shift+enter', { activeEditorIsPinned: false }), 'workbench.action.pinEditor');
    assert.equal(resolve(macLayered, 'cmd+k shift+enter', { activeEditorIsPinned: true }), 'workbench.action.unpinEditor');
    assert.equal(resolve(macLayered, 'cmd+k cmd+r', { editorTextFocus: true, resourceScheme: 'file' }), 'git.revertSelectedRanges');
    assert.equal(resolve(macLayered, 'cmd+k cmd+r', { editorTextFocus: true, resourceScheme: 'untitled' }), 'workbench.action.keybindingsReference');
    assert.equal(resolve(macLayered, 'cmd+k cmd+r', { editorTextFocus: true, resourceScheme: 'file', operationInProgress: true }), 'workbench.action.keybindingsReference');
    assert.equal(resolve(macLayered, 'cmd+k alt+cmd+s', { editorTextFocus: true, resourceScheme: 'file' }), 'git.stageSelectedRanges');
    assert.equal(resolve(macLayered, 'cmd+k cmd+n', { editorTextFocus: true, isInDiffEditor: true, isInDiffRightEditor: true, resourceScheme: 'git' }), 'git.unstageSelectedRanges');
    assert.equal(resolve(macLayered, 'cmd+k cmd+k', { editorTextFocus: true, selectionAnchorSet: true }), 'editor.action.selectFromAnchorToCursor');
    assert.equal(resolve(macLayered, 'escape', { editorTextFocus: true, selectionAnchorSet: true }), 'editor.action.cancelSelectionAnchor');
    assert.equal(resolve(macLayered, 'escape', { editorTextFocus: true, selectionAnchorSet: true, accessibleDiffViewerVisible: true }), 'closeAccessibleDiffViewer');
    assert.equal(resolve(macLayered, 'alt+f5', { textCompareEditorVisible: true, textCompareEditorActive: true }), 'workbench.action.compareEditor.nextChange');
    assert.equal(resolve(macLayered, 'shift+alt+f5', { textCompareEditorVisible: true, textCompareEditorActive: true }), 'workbench.action.compareEditor.previousChange');
    assert.equal(resolve(macLayered, 'alt+f5', { editorTextFocus: true, textCompareEditorActive: false, quickDiffDecorationCount: 1 }), 'workbench.action.editor.nextChange');
    assert.equal(resolve(macLayered, 'shift+alt+f5', { editorTextFocus: true, textCompareEditorActive: false, quickDiffDecorationCount: 1 }), 'workbench.action.editor.previousChange');
    assert.equal(resolve(macLayered, 'f7', { editorTextFocus: true, hasWordHighlights: true, isInDiffEditor: false }), 'editor.action.wordHighlight.next');
    assert.equal(resolve(macLayered, 'f7', { editorTextFocus: true, hasWordHighlights: true, isInDiffEditor: true }), 'editor.action.accessibleDiffViewer.next');
    assert.equal(resolve(macLayered, 'f7', { editorTextFocus: true, hasWordHighlights: false, isInDiffEditor: true }), 'editor.action.accessibleDiffViewer.next');
    assert.equal(resolve(macLayered, 'shift+f7', { editorTextFocus: true, hasWordHighlights: true, isInDiffEditor: false }), 'editor.action.wordHighlight.prev');
    assert.equal(resolve(macLayered, 'shift+f7', { editorTextFocus: true, hasWordHighlights: true, isInDiffEditor: true }), 'editor.action.accessibleDiffViewer.prev');
    assert.equal(resolve(macLayered, 'shift+f7', { editorTextFocus: true, hasWordHighlights: false, isInDiffEditor: true }), 'editor.action.accessibleDiffViewer.prev');
    assert.equal(resolve(macLayered, 'shift+cmd+.', { 'config.breadcrumbs.enabled': true, breadcrumbsPossible: true, breadcrumbsVisible: true, editorTextFocus: true, editorReadonly: false }), 'breadcrumbs.focusAndSelect');
    assert.equal(resolve(macLayered, 'shift+cmd+.', { 'config.breadcrumbs.enabled': false, breadcrumbsPossible: true, breadcrumbsVisible: false, editorTextFocus: true, editorReadonly: false }), 'breadcrumbs.toggleToOn');
    assert.equal(resolve(macLayered, 'shift+cmd+.', { 'config.breadcrumbs.enabled': true, breadcrumbsPossible: false, breadcrumbsVisible: false, editorTextFocus: true, editorReadonly: false }), 'editor.action.inPlaceReplace.down');
    assert.equal(resolve(macLayered, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': true, breadcrumbsPossible: true, breadcrumbsVisible: true, editorTextFocus: true, editorReadonly: false }), 'breadcrumbs.focusAndSelect');
    assert.equal(resolve(macLayered, 'ctrl+shift+.', { 'config.breadcrumbs.enabled': false, breadcrumbsPossible: true, breadcrumbsVisible: false, editorTextFocus: true, editorReadonly: false }), 'breadcrumbs.toggleToOn');
    assert.equal(resolve(macLayered, 'alt+cmd+backspace', { filesExplorerFocus: true, foldersViewVisible: true }), 'deleteFile');
    assert.equal(resolve(macLayered, 'alt+cmd+backspace', { filesExplorerFocus: true, foldersViewVisible: true, inputFocus: true }), null);
    assert.equal(resolve(macLayered, 'cmd+k f', { workspaceFolderCount: 0 }), null);
    assert.equal(resolve(macLayered, 'cmd+k f', { workspaceFolderCount: 1 }), 'workbench.action.closeFolder');
  });
});
