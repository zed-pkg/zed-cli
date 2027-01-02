// Run with a trusted atto-platform-conformance checkout and common-source inventory.
// Read-only graph comparison only. No compiler or target execution.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {readFileSync} from 'node:fs';
import {resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const [cli, inventory, platform] = process.argv.slice(2);
assert(cli && inventory && platform, 'expected ZED INVENTORY PLATFORM_CHECKOUT');
const read = file => JSON.parse(readFileSync(file, 'utf8'));
const {verifyProfileGraph} = await import(pathToFileURL(resolve(platform, 'lib/atto-library-profiles-v1.mjs')));
const contract = read(resolve(platform, 'contracts/atto-library-profiles-v1.json'));
const sources = read(inventory).sources;
const ids = new Map(sources.map((s,i) => [s.path, 'lib' + i]));
// Only map capabilities represented in the current common-source inventory.
const requirements = new Map([['pure', []], ['allocator', ['allocator']],
  ['os.stdio', ['os_io']], ['os.fs', ['os_io']], ['os.net', ['os_io']],
  ['os.process', ['os_io']], ['os.clock', ['os_io']], ['host.scheduler', ['executor']],
  ['actor.runtime', ['executor', 'mailbox', 'supervision']]
]);
const required = s => [...new Set([...s.capabilities, ...(s.layer === 'alloc' ? ['allocator'] : [])])].filter(c => c !== 'pure');
const modules = sources.map(s => ({
  id: ids.get(s.path), tier: s.layer, imports: s.imports.map(p => ids.get(p)),
  requires: [...new Set(required(s).flatMap(c => {
    assert(requirements.has(c), 'unmapped source capability ' + c);
    return requirements.get(c);
  }))]
}));
for (const profile of ['core', 'alloc', 'std', 'alloc+actor', 'std+actor']) {
  const plan = JSON.parse(execFileSync(cli, ['attolang','layers',inventory,'--profile',profile], {encoding:'utf8'}));
  assert.equal(plan.execution, 'NOT_EXECUTED');
  assert.equal(plan.profile, profile);
  const tiers = contract.profiles.find(p => p.id === profile).tiers;
  const included = sources.filter(s => tiers.includes(s.layer));
  assert.deepEqual([...plan.paths].sort(), included.map(s => s.path).sort());
  assert.deepEqual(plan.requiredCapabilities, [...new Set(included.flatMap(required))].sort());
  const positions = new Map(plan.paths.map((p,i) => [p,i]));
  for (const s of included) {
    for (const dep of s.imports) assert(positions.get(dep) < positions.get(s.path));
  }
  // Each application root is limited to 64 imports by the platform contract.
  const roots = [], graph = [...modules];
  for (let i=0; i<plan.paths.length; i+=64) {
    const id = 'app' + i;
    roots.push(id);
    graph.push({id, tier:'app', requires:[], imports:plan.paths.slice(i,i+64).map(p => ids.get(p))});
  }
  const result = verifyProfileGraph(contract, {profile, modules: graph, roots});
  assert.equal(result.status, 'CONTRACT_GRAPH_ONLY');
  assert.equal(result.visited.length, roots.length + plan.paths.length);
  console.log(profile, plan.paths.length, result.status);
}
