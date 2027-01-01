import { ACTION_IDS } from '../../ui/desktop-web/src/actions.ts';

// Check the public action contract against the runbook's action column. A listed
// action is a planned case, never evidence that its states have been exercised.
export function auditGuiCoverage(markdown, actionIds = ACTION_IDS) {
  const cases = markdown.split(/\r?\n/).filter(line => /^\| [A-Z]\d+ \|/.test(line)).map(line => {
    const columns = line.split('|').slice(1, -1).map(column => column.trim());
    // The X table combines target and state. A short action row
    // is missing a column and cannot use its operation as its precondition.
    const cross = columns[0].startsWith('X');
    const actions = cross ? [] : [...(columns[1] ?? '').matchAll(/`([^`]+)`/g)].map(match => match[1]);
    const offset = cross ? 1 : 2;
    return { id: columns[0], actions,
      state: columns[offset], operation: columns[offset + 1],
      expected: columns.length === offset + 3 && columns[1] ? columns[offset + 2] : undefined };
  });
  const actual = new Set(cases.flatMap(row => row.actions));
  const expected = new Set(actionIds);
  const seen = new Set(), duplicates = [];
  for (const row of cases) { if (seen.has(row.id)) duplicates.push(row.id); seen.add(row.id); }
  return { action_count: expected.size, case_count: cases.length,
    missing_actions: [...expected].filter(id => !actual.has(id)),
    unknown_actions: [...actual].filter(id => !expected.has(id)),
    duplicate_cases: duplicates,
    incomplete_cases: cases.filter(row => !row.state || !row.operation || !row.expected).map(row => row.id),
    cases };
}

// A case row quotes screen text as 「…」. The quote must still be shown by the
// product, otherwise the expected result describes a screen that no longer
// exists. 旧「…」 names a retired label that must stay absent.
export function auditRunbookLabels(markdown, productText) {
  const missing = [], retired = [];
  for (const line of markdown.split(/\r?\n/).filter(row => /^\| [A-Z]\d+ \|/.test(row))) {
    const id = line.split('|')[1].trim();
    for (const match of line.matchAll(/(旧)?「([^」]+)」/g)) {
      const present = productText.includes(match[2]);
      if (match[1] && present) retired.push(`${id}: ${match[2]}`);
      if (!match[1] && !present) missing.push(`${id}: ${match[2]}`);
    }
  }
  return { missing_labels: missing, retired_labels_present: retired };
}
