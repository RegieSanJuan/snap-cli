// Read the existing report's §6.4 counts. Displayed percentages are rounded.
import { readFileSync } from 'node:fs';
import assert from 'node:assert/strict';

const report = readFileSync(process.argv[2], 'utf8');
const table = report.split('\n## Critical failure rate\n')[1].split('\n## ')[0];
const classes = ['wrong_target', 'false_success', 'hang', 'leak', 'unrecoverable_session'];
const tools = new Set();
let aboveOne = false;
for (const arm of ['playwright-cli/default', 'playwright-cli/settle0', 'agent-browser/default']) {
  for (const name of classes) {
    const prefix = `| ${arm} | ${name} | `;
    const rows = table.split('\n').filter(line => line.startsWith(prefix));
    assert.equal(rows.length, 1, `Expected one row for ${arm} ${name}`);
    const counts = rows[0].slice(prefix.length).split(' | ').slice(0, 2);
    assert(counts.every(value => /^\d+$/.test(value)));
    const [events, total] = counts.map(Number);
    assert(Number.isSafeInteger(events) && Number.isSafeInteger(total));
    assert(total > 0 && events >= 0 && events <= total);
    if (100 * events >= total) aboveOne = true;
    if (100 * events >= 5 * total) {
      tools.add(arm.split('/')[0]);
      console.log(`- ${arm} ${name} reached 5% (${events}/${total})`);
    }
  }
}
if (tools.size !== 2) {
  console.log(aboveOne ? '- Gap unproven. Both tools must reach 5%.' :
    '- STOP. Neither tool reached 1% in any critical class.');
  process.exitCode = 1;
}
