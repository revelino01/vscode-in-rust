'use strict';

// Every color of the bundled Dark and Light Modern themes is either resolved into the
// workbench styles or listed with the reason no surface uses it.

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const fs = require('fs');
const path = require('path');

const { REPO_ROOT } = require('./helpers');

const crates = path.join(REPO_ROOT, 'crates');
const fixtures = path.join(REPO_ROOT, 'tests', 'gui', 'fixtures');
const parseTheme = (name) => JSON.parse(
  fs.readFileSync(path.join(REPO_ROOT, 'resources', 'default-themes', `${name}.json`), 'utf8')
    .replace(/^\s*\/\/.*$/gm, '')
    .replace(/,(\s*[}\]])/g, '$1')
);
const stylesPath = path.join(crates, 'rustcode-platform', 'src', 'render', 'theme_style.rs');
// Only production code counts: the tests at the end of the file name tokens too.
const styles = fs.readFileSync(stylesPath, 'utf8').split(/#\[cfg\(test\)\]/)[0];

describe('theme color token coverage', () => {
  test('all bundled Dark and Light Modern theme colors are resolved or listed with reasons', () => {
    const themed = new Set(['dark_modern', 'light_modern']
      .flatMap((name) => Object.keys(parseTheme(name).colors || {})));
    assert.ok(themed.size > 100, 'theme colors look truncated');

    const resolved = (key) => styles.includes(`"${key}"`);
    const reasons = JSON.parse(
      fs.readFileSync(path.join(fixtures, 'unmapped-colors.json'), 'utf8')
    );
    const listed = Object.values(reasons).flat();

    const unexplained = [...themed].filter((key) => !resolved(key) && !listed.includes(key));
    assert.deepStrictEqual(unexplained, [], 'theme colors neither resolved nor explained');
    const stale = listed.filter((key) => resolved(key) || !themed.has(key));
    assert.deepStrictEqual(stale, [], 'listed as unmapped but resolved or not in the themes');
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
