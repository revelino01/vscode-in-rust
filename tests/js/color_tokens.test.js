'use strict';

// Every color of the bundled Dark/Light Modern themes AND every other bundled default/HC
// theme is either resolved into workbench styles or explicitly listed with a non-empty,
// deduplicated rationale in `unmapped-colors.json`. Regression ratchets prevent moving
// previously resolved tokens back to the unmapped list.

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');

const { REPO_ROOT } = require('./helpers');

const crates = path.join(REPO_ROOT, 'crates');
const fixtures = path.join(REPO_ROOT, 'tests', 'gui', 'fixtures');
const parseThemeFile = (filePath) => JSON.parse(
  fs.readFileSync(filePath, 'utf8')
    .replace(/^\s*\/\/.*$/gm, '')
    .replace(/,(\s*[}\]])/g, '$1'),
);
const parseDefaultTheme = (name) =>
  parseThemeFile(path.join(REPO_ROOT, 'resources', 'default-themes', `${name}.json`));

const stylesPath = path.join(crates, 'rustcode-platform', 'src', 'render', 'theme_style.rs');
// Only production code counts: the tests at the end of the file name tokens too.
const styles = fs.readFileSync(stylesPath, 'utf8').split(/#\[cfg\(test\)\]/)[0];
const resolved = (key) => styles.includes(`"${key}"`);

function listAllBundledThemeFiles() {
  const dirs = [
    path.join(REPO_ROOT, 'resources', 'default-themes'),
    path.join(REPO_ROOT, 'resources', 'themes'),
  ];
  const files = [];
  for (const dir of dirs) {
    if (!fs.existsSync(dir)) continue;
    for (const name of fs.readdirSync(dir).filter((f) => f.endsWith('.json')).sort()) {
      files.push(path.join(dir, name));
    }
  }
  return files;
}

const MIN_RESOLVED_MODERN_TOKENS = 150;
const MIN_RESOLVED_ALL_BUNDLED_TOKENS = 244;

describe('theme color token coverage', () => {
  test('unmapped-colors.json groups are non-empty, sorted, deduplicated, and explicitly categorized', () => {
    const reasons = JSON.parse(
      fs.readFileSync(path.join(fixtures, 'unmapped-colors.json'), 'utf8'),
    );
    const seen = new Set();
    for (const [reason, tokens] of Object.entries(reasons)) {
      assert.ok(
        reason.startsWith('out-of-scope ') || reason.startsWith('deferred '),
        `unmapped-colors group '${reason}' must be prefixed with 'out-of-scope ' or 'deferred '`,
      );
      assert.ok(Array.isArray(tokens) && tokens.length > 0, `group '${reason}' must be non-empty`);
      const sorted = [...tokens].sort();
      assert.deepStrictEqual(tokens, sorted, `group '${reason}' must be sorted alphabetically`);
      for (const token of tokens) {
        assert.ok(!seen.has(token), `duplicate token '${token}' in unmapped-colors.json`);
        seen.add(token);
      }
    }
  });

  test('all bundled Dark and Light Modern theme colors are resolved or listed with reasons', () => {
    const themed = new Set(
      ['dark_modern', 'light_modern'].flatMap((name) => Object.keys(parseDefaultTheme(name).colors || {})),
    );
    assert.ok(themed.size > 100, 'theme colors look truncated');

    const reasons = JSON.parse(
      fs.readFileSync(path.join(fixtures, 'unmapped-colors.json'), 'utf8'),
    );
    const listed = new Set(Object.values(reasons).flat());

    const resolvedCount = [...themed].filter((key) => resolved(key)).length;
    assert.ok(
      resolvedCount >= MIN_RESOLVED_MODERN_TOKENS,
      `Dark/Light Modern resolved token count regressed: ${resolvedCount} < ${MIN_RESOLVED_MODERN_TOKENS}`,
    );

    const unexplained = [...themed].filter((key) => !resolved(key) && !listed.has(key));
    assert.deepStrictEqual(unexplained, [], 'Modern theme colors neither resolved nor explained');
  });

  test('all 17 bundled themes have 100% accounted color tokens with zero stale unmapped entries', () => {
    const files = listAllBundledThemeFiles();
    assert.ok(files.length >= 17, `expected at least 17 bundled themes, found ${files.length}`);

    const allThemed = new Set(
      files.flatMap((filePath) => Object.keys(parseThemeFile(filePath).colors || {})),
    );
    assert.ok(allThemed.size > 200, 'combined bundled theme tokens look truncated');

    const reasons = JSON.parse(
      fs.readFileSync(path.join(fixtures, 'unmapped-colors.json'), 'utf8'),
    );
    const listed = Object.values(reasons).flat();
    const listedSet = new Set(listed);

    const resolvedCount = [...allThemed].filter((key) => resolved(key)).length;
    assert.ok(
      resolvedCount >= MIN_RESOLVED_ALL_BUNDLED_TOKENS,
      `All-theme resolved token count regressed: ${resolvedCount} < ${MIN_RESOLVED_ALL_BUNDLED_TOKENS}`,
    );

    const unexplained = [...allThemed].filter((key) => !resolved(key) && !listedSet.has(key));
    assert.deepStrictEqual(unexplained, [], 'Bundled theme colors neither resolved nor explained');

    const stale = listed.filter((key) => resolved(key) || !allThemed.has(key));
    assert.deepStrictEqual(stale, [], 'Listed as unmapped but now resolved or absent from themes');
  });

  test('all resolved ChromeColors and WidgetColors fields are drawn in crate sources', () => {
    const sources = [];
    const walk = (dir) => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) walk(full);
        else if (entry.name.endsWith('.rs') && full !== stylesPath) {
          sources.push(fs.readFileSync(full, 'utf8'));
        }
      }
    };
    walk(crates);
    const all = sources.join('\n');

    const groups = [['chrome', 'ChromeColors'], ['widgets', 'WidgetColors']];
    for (const [member, type] of groups) {
      const body = styles.slice(styles.indexOf(`pub struct ${type} {`));
      const fields = [...body.slice(0, body.indexOf('\n}')).matchAll(/pub (\w+): Rgba/g)]
        .map((m) => m[1]);
      assert.ok(fields.length > 10, `${type}: fields not found`);
      // rustfmt may break the line between `chrome` and the field.
      const used = new Set([...all.matchAll(new RegExp(`${member}[ \\t\\r\\n]*[.](\\w+)`, 'g'))]
        .map((m) => m[1]));
      const unused = fields.filter((field) => !used.has(field)
        && !styles.includes(`self.${member}.${field}`));
      assert.deepStrictEqual(unused, [], `${type}: resolved but never drawn`);
    }
  });
});
