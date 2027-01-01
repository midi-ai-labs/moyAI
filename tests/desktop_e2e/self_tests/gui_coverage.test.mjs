import assert from 'node:assert/strict';
import test from 'node:test';
import { readFile, readdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { auditGuiCoverage, auditRunbookLabels } from '../gui_coverage.mjs';
import { SETTINGS_CONTROL_PLAN } from '../scenarios/settings_control_plan.mjs';
import { scenarioIds } from '../scenario_registry.mjs';

test('every current Desktop action has a state, operation and expected result in the GUI runbook', async () => {
  const audit = auditGuiCoverage(await readFile(new URL('../MANUAL_GUI_COVERAGE.md', import.meta.url), 'utf8'));
  assert.deepEqual(audit.missing_actions, [], 'new public actions need a GUI case');
  assert.deepEqual(audit.unknown_actions, [], 'retired public actions must not be counted as current cases');
  assert.deepEqual(audit.duplicate_cases, []);
  assert.deepEqual(audit.incomplete_cases, []);
});

test('field runbook lists the complete GUI operation plan without stale field keys', async () => {
  const doc = await readFile(new URL('../MANUAL_GUI_COVERAGE.md', import.meta.url), 'utf8');
  const keys = [...doc.matchAll(/^\| `([a-z_]+\.[a-z_]+)` \|/gm)].map(match => match[1]).sort();
  assert.deepEqual(keys, SETTINGS_CONTROL_PLAN.map(row => row.key).sort());
});

test('coverage audit detects additions, removals, empty criteria and duplicate case IDs', () => {
  const doc = '| C01 | `save` | dirty | click | saved |\n| C01 | `retired` | idle | click | |';
  const audit = auditGuiCoverage(doc, ['save', 'cancel']);
  assert.deepEqual(audit.missing_actions, ['cancel']);
  assert.deepEqual(audit.unknown_actions, ['retired']);
  assert.deepEqual(audit.duplicate_cases, ['C01']);
  assert.deepEqual(audit.incomplete_cases, ['C01']);
});

test('a missing action column or state cannot be mistaken for a cross-cutting case', () => {
  const doc = [
    '| C01 | `save` | click | saved |',
    '| C02 | | dirty | click | saved |',
    '| C03 | `old_action` | dirty | click | saved |',
    '| X01 | IME | Enter | no early send |',
    '| X02 | | Escape | dialog closed |',
  ].join('\n');
  const audit = auditGuiCoverage(doc, ['save']);
  assert.deepEqual(audit.incomplete_cases, ['C01', 'C02', 'X02']);
  assert.deepEqual(audit.unknown_actions, ['old_action']);
  assert.deepEqual(audit.cases[3], {
    id: 'X01', actions: [], state: 'IME', operation: 'Enter', expected: 'no early send',
  });
});

// Screen text comes from the frontend and from Rust projections. Test files are
// left out so a label kept alive only by an old assertion still counts as gone.
async function productText() {
  const repository = fileURLToPath(new URL('../../../', import.meta.url));
  const files = [];
  async function walk(directory, extensions) {
    for (const entry of await readdir(directory, { withFileTypes: true })) {
      const full = path.join(directory, entry.name);
      if (entry.isDirectory()) { if (!['node_modules', 'dist', 'test', 'tests'].includes(entry.name)) await walk(full, extensions); }
      else if (extensions.some(extension => entry.name.endsWith(extension)) && !/tests?\.rs$/.test(entry.name)) files.push(full);
    }
  }
  await walk(path.join(repository, 'ui/desktop-web/src'), ['.ts', '.html', '.json']);
  await walk(path.join(repository, 'src'), ['.rs']);
  return (await Promise.all(files.map(file => readFile(file, 'utf8')))).join('\n');
}

test('screen text quoted in GUI runbook cases is still shown by the product', async () => {
  const audit = auditRunbookLabels(await readFile(new URL('../MANUAL_GUI_COVERAGE.md', import.meta.url), 'utf8'), await productText());
  assert.deepEqual(audit.missing_labels, [], 'update the expected result to the current screen text');
  assert.deepEqual(audit.retired_labels_present, [], 'a retired label is shown again');
});

test('label audit separates current, missing and retired screen text', () => {
  const doc = '| S01 | `a` | idle | 「保存」を押す | 旧「配信」が出ない |\n| S02 | `b` | idle | 「削除」を押す | 「完了」 |\n本文の「対象外」';
  assert.deepEqual(auditRunbookLabels(doc, 'button 保存 / 配信 / 完了'),
    { missing_labels: ['S02: 削除'], retired_labels_present: ['S01: 配信'] });
});

test('the GUI runbook and registry agree even for manual and externally gated scenarios', async () => {
  const doc = await readFile(new URL('../MANUAL_GUI_COVERAGE.md', import.meta.url), 'utf8');
  const references = doc.split(/\r?\n/).filter(line => /^(自動補助|手動試験):/.test(line))
    .flatMap(line => [...line.matchAll(/`([^`]+)`/g)].map(match => match[1]));
  assert.deepEqual([...new Set(references)].sort(), [...scenarioIds].sort());
});

test('Hub integration audit lists the registered connection and shared-work scenarios once', async () => {
  const doc = await readFile(new URL('../HUB_DESKTOP_COVERAGE.md', import.meta.url), 'utf8');
  const listed = [...doc.matchAll(/^\| `([a-z][a-z0-9.-]+)` \|/gm)].map(match => match[1]);
  const current = scenarioIds.filter(id => id.startsWith('hub.')
    || /^settings\.(shared-work(?:-.*)?|project-folder-recovery|device-execution|initial-setup-hub(?:-.*)?)$/.test(id)
    || ['onboarding.win-a-to-win-b', 'project.four-device-acceptance'].includes(id));
  assert.deepEqual(listed.sort(), current.sort());
});
