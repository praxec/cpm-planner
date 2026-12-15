// close-released-issues.test.mjs — offline tests for close-released-issues.mjs.
// The GitHub API is replaced by an in-memory fake; nothing touches the network.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { closingRefs, closeReleasedIssues } from './close-released-issues.mjs';

const REPO = 'praxec/cpm-planner';

test('closingRefs reads every GitHub closing keyword', () => {
  const body = 'Closes #1, fixes #2. Resolved #3\nFIXED: #4 close #5 resolves #6 fix #7 closed #8 resolve #9';
  assert.deepEqual(closingRefs(body, REPO), [1, 2, 3, 4, 5, 6, 7, 8, 9]);
});

test('closingRefs ignores "Part of" and bare mentions', () => {
  assert.deepEqual(closingRefs('Part of #10. See #11. Related to #12.', REPO), []);
});

test('closingRefs accepts this repository by slug or URL and ignores other repositories', () => {
  const body = [
    'Closes praxec/cpm-planner#20',
    'Closes Praxec/CPM-Planner#21',
    'Fixes https://github.com/praxec/cpm-planner/issues/22',
    'Fixes other/repo#23',
    'Fixes https://github.com/other/repo/issues/24',
  ].join('\n');
  assert.deepEqual(closingRefs(body, REPO), [20, 21, 22]);
});

test('closingRefs ignores code spans and fenced code', () => {
  const body = 'Write `Closes #30` in the body.\n```\nFixes #31\n```\nCloses #32';
  assert.deepEqual(closingRefs(body, REPO), [32]);
});

test('closingRefs needs the keyword as a whole word and deduplicates', () => {
  assert.deepEqual(closingRefs('prefixes #40 discloses #41 Closes #42 closes #42', REPO), [42]);
  assert.deepEqual(closingRefs('', REPO), []);
  assert.deepEqual(closingRefs(null, REPO), []);
});

// A fake GitHub: release #100 (dev -> main) carries commits from feature PRs.
function fakeGitHub({ release = {}, issues = {}, commitPrs = {}, commits = ['a', 'b', 'c'] } = {}) {
  const calls = [];
  const state = structuredClone(issues);
  const releasePr = {
    number: 100,
    merged_at: '2026-12-14T22:47:41Z',
    base: { ref: 'main', repo: { default_branch: 'main' } },
    ...release,
  };
  const fetchImpl = async (url, init) => {
    const path = url.replace('https://api.github.com', '').replace(/[?&]per_page=100&page=\d+/, '');
    const page = Number((url.match(/[?&]page=(\d+)/) ?? [0, 1])[1]);
    calls.push({ method: init.method, path, body: init.body ? JSON.parse(init.body) : undefined });
    const ok = (data, status = 200) => ({ ok: true, status, json: async () => data, text: async () => '' });
    let m;
    if (init.method === 'GET' && path === `/repos/${REPO}/pulls/100`) return ok(releasePr);
    if (init.method === 'GET' && path === `/repos/${REPO}/pulls/100/commits`)
      return ok(page === 1 ? commits.map((sha) => ({ sha })) : []);
    if (init.method === 'GET' && (m = path.match(/\/commits\/(\w+)\/pulls$/))) return ok(commitPrs[m[1]] ?? []);
    if ((m = path.match(/\/issues\/(\d+)$/))) {
      const n = Number(m[1]);
      if (init.method === 'GET') return ok(state[n]);
      if (init.method === 'PATCH') {
        state[n] = { ...state[n], ...JSON.parse(init.body) };
        return ok(state[n]);
      }
    }
    if (init.method === 'POST' && /\/issues\/\d+\/comments$/.test(path)) return ok({}, 201);
    return { ok: false, status: 404, json: async () => ({}), text: async () => `no fake for ${init.method} ${path}` };
  };
  return { fetchImpl, calls, state };
}

const feature = (number, body, base = 'dev') => ({ number, body, merged_at: '2026-12-14T19:43:06Z', base: { ref: base } });

test('closes the open issues fixed by the dev PRs in the release, once each', async () => {
  const gh = fakeGitHub({
    commitPrs: {
      a: [feature(167, 'Closes #143\nCloses #144\nPart of #150')],
      b: [feature(169, 'Fixes #144 and resolves #145')],
      c: [feature(100, 'Closes #999', 'main')],
    },
    issues: {
      143: { state: 'open' },
      144: { state: 'open' },
      145: { state: 'closed' },
    },
  });
  const { closed, skipped } = await closeReleasedIssues({
    releasePr: '100', repository: REPO, token: 't', fetchImpl: gh.fetchImpl, log: () => {},
  });
  assert.deepEqual(closed, [{ number: 143, prs: [167] }, { number: 144, prs: [167, 169] }]);
  assert.deepEqual(skipped, [{ number: 145, reason: 'already closed' }]);
  assert.equal(gh.state[143].state, 'closed');
  assert.equal(gh.state[143].state_reason, 'completed');
  assert.equal(gh.state[144].state, 'closed');
  const comment = gh.calls.find((c) => c.method === 'POST' && c.path.endsWith('/issues/144/comments'));
  assert.match(comment.body.body, /Fixed by #167, #169 and released to `main` by #100\./);
  assert.ok(!gh.calls.some((c) => c.path.includes('/issues/999')), 'the release PR body itself is ignored');
  assert.ok(!gh.calls.some((c) => c.path.includes('/issues/150')), '"Part of" is never closed');
});

test('skips a referenced number that is a pull request', async () => {
  const gh = fakeGitHub({
    commits: ['a'],
    commitPrs: { a: [feature(167, 'Closes #160')] },
    issues: { 160: { state: 'open', pull_request: {} } },
  });
  const { closed, skipped } = await closeReleasedIssues({
    releasePr: '100', repository: REPO, token: 't', fetchImpl: gh.fetchImpl, log: () => {},
  });
  assert.deepEqual(closed, []);
  assert.deepEqual(skipped, [{ number: 160, reason: 'is a pull request' }]);
  assert.equal(gh.state[160].state, 'open');
});

test('dry run reports and changes nothing', async () => {
  const gh = fakeGitHub({
    commits: ['a'],
    commitPrs: { a: [feature(167, 'Closes #143')] },
    issues: { 143: { state: 'open' } },
  });
  const lines = [];
  const { closed } = await closeReleasedIssues({
    releasePr: '100', repository: REPO, token: 't', dryRun: true, fetchImpl: gh.fetchImpl, log: (l) => lines.push(l),
  });
  assert.deepEqual(closed, [{ number: 143, prs: [167] }]);
  assert.equal(gh.state[143].state, 'open');
  assert.ok(!gh.calls.some((c) => c.method !== 'GET'), 'a dry run only reads');
  assert.ok(lines.includes('would close #143 (fixed by #167)'));
});

test('refuses a pull request that did not merge into the default branch', async () => {
  for (const release of [{ merged_at: null }, { base: { ref: 'dev', repo: { default_branch: 'main' } } }]) {
    const gh = fakeGitHub({ release });
    await assert.rejects(
      closeReleasedIssues({ releasePr: '100', repository: REPO, token: 't', fetchImpl: gh.fetchImpl, log: () => {} }),
      /not a pull request merged into the default branch/,
    );
    assert.ok(!gh.calls.some((c) => c.method !== 'GET'));
  }
});

test('refuses a release at the 250-commit API limit instead of closing a partial set', async () => {
  const gh = fakeGitHub({ commits: Array.from({ length: 250 }, (_, i) => `s${i}`) });
  await assert.rejects(
    closeReleasedIssues({ releasePr: '100', repository: REPO, token: 't', fetchImpl: gh.fetchImpl, log: () => {} }),
    /API limit/,
  );
});
