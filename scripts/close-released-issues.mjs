#!/usr/bin/env node
// close-released-issues.mjs — close the issues a release fixed.
//
// GitHub only acts on "Closes #N" when the pull request carrying it merges into
// the default branch (`main`). Feature pull requests merge into `dev`, so their
// closing keywords never fire, and the `dev` -> `main` release pull request does
// not inherit them. This script runs when a release pull request merges into
// `main`: it walks the release's commits, finds the pull requests merged into
// `dev` that produced them, reads their closing keywords and closes each issue
// that is still open, with a comment naming the feature and release PRs.
//
// Usage: node scripts/close-released-issues.mjs <release-pr-number>
// Env:   GITHUB_TOKEN (issues: write, pull-requests: read, contents: read)
//        GITHUB_REPOSITORY (owner/name)
//        DRY_RUN=1 lists what would be closed and changes nothing.

const KEYWORD = String.raw`(?:close[sd]?|fix(?:e[sd])?|resolve[sd]?)`;

/**
 * Issue numbers a pull request body closes, in first-seen order. Matches the
 * GitHub closing keywords followed by `#N`, `owner/repo#N` for this repository,
 * or this repository's issue URL. References to other repositories are ignored,
 * and so is anything inside fenced or inline code.
 */
export function closingRefs(body, repository) {
  if (!body) return [];
  const text = body.replace(/```[\s\S]*?```/g, ' ').replace(/`[^`\n]*`/g, ' ');
  const repo = repository.toLowerCase();
  const target = String.raw`(?:([\w.-]+\/[\w.-]+)#(\d+)|#(\d+)|https:\/\/github\.com\/([\w.-]+\/[\w.-]+)\/issues\/(\d+))`;
  const re = new RegExp(String.raw`\b${KEYWORD}:?\s+${target}`, 'gi');
  const seen = new Set();
  const out = [];
  for (const m of text.matchAll(re)) {
    const [, slug, slugNum, bareNum, urlSlug, urlNum] = m;
    let n = null;
    if (bareNum) n = bareNum;
    else if (slug && slug.toLowerCase() === repo) n = slugNum;
    else if (urlSlug && urlSlug.toLowerCase() === repo) n = urlNum;
    if (n === null) continue;
    const num = Number(n);
    if (!seen.has(num)) {
      seen.add(num);
      out.push(num);
    }
  }
  return out;
}

function makeApi(token, fetchImpl) {
  return async function api(method, path, body) {
    const res = await fetchImpl(`https://api.github.com${path}`, {
      method,
      headers: {
        Accept: 'application/vnd.github+json',
        Authorization: `Bearer ${token}`,
        'X-GitHub-Api-Version': '2022-11-28',
        ...(body ? { 'Content-Type': 'application/json' } : {}),
      },
      body: body ? JSON.stringify(body) : undefined,
    });
    if (!res.ok) {
      const text = await res.text();
      throw new Error(`${method} ${path} -> ${res.status}: ${text.slice(0, 300)}`);
    }
    return res.status === 204 ? null : res.json();
  };
}

async function paged(api, path) {
  const all = [];
  for (let page = 1; ; page++) {
    const sep = path.includes('?') ? '&' : '?';
    const batch = await api('GET', `${path}${sep}per_page=100&page=${page}`);
    all.push(...batch);
    if (batch.length < 100) return all;
  }
}

/**
 * Close the issues fixed by the `dev` pull requests a release brings to `main`.
 * Returns `{ closed, skipped }` for the summary and the tests.
 */
export async function closeReleasedIssues({
  releasePr,
  repository,
  token,
  dryRun = false,
  fetchImpl = globalThis.fetch,
  log = console.log,
}) {
  const api = makeApi(token, fetchImpl);
  const base = `/repos/${repository}`;

  const release = await api('GET', `${base}/pulls/${releasePr}`);
  if (!release.merged_at || release.base.ref !== release.base.repo.default_branch) {
    throw new Error(
      `#${releasePr} is not a pull request merged into the default branch (base '${release.base.ref}', merged ${release.merged_at ?? 'no'}).`,
    );
  }

  // The commits a pull request lists stop at 250; a release past that must be
  // split, so refuse rather than close a partial set silently.
  const commits = await paged(api, `${base}/pulls/${releasePr}/commits`);
  if (commits.length >= 250) {
    throw new Error(`#${releasePr} lists ${commits.length} commits, the API limit; close its issues by hand.`);
  }

  // issue number -> the feature pull requests that close it
  const fixes = new Map();
  const seenPrs = new Set();
  for (const c of commits) {
    const prs = await api('GET', `${base}/commits/${c.sha}/pulls`);
    for (const pr of prs) {
      if (pr.number === Number(releasePr) || seenPrs.has(pr.number)) continue;
      if (!pr.merged_at || pr.base.ref === release.base.ref) continue;
      seenPrs.add(pr.number);
      for (const n of closingRefs(pr.body, repository)) {
        if (!fixes.has(n)) fixes.set(n, []);
        fixes.get(n).push(pr.number);
      }
    }
  }

  const closed = [];
  const skipped = [];
  for (const [n, prs] of [...fixes.entries()].sort((a, b) => a[0] - b[0])) {
    const issue = await api('GET', `${base}/issues/${n}`);
    if (issue.pull_request) {
      skipped.push({ number: n, reason: 'is a pull request' });
      continue;
    }
    if (issue.state !== 'open') {
      skipped.push({ number: n, reason: 'already closed' });
      continue;
    }
    const via = prs.map((p) => `#${p}`).join(', ');
    if (dryRun) {
      log(`would close #${n} (fixed by ${via})`);
    } else {
      await api('POST', `${base}/issues/${n}/comments`, {
        body: `Fixed by ${via} and released to \`${release.base.ref}\` by #${releasePr}. Closed automatically: GitHub only acts on closing keywords in pull requests that target the default branch.`,
      });
      await api('PATCH', `${base}/issues/${n}`, { state: 'closed', state_reason: 'completed' });
      log(`closed #${n} (fixed by ${via})`);
    }
    closed.push({ number: n, prs });
  }
  for (const s of skipped) log(`skipped #${s.number}: ${s.reason}`);
  log(`${dryRun ? 'would close' : 'closed'} ${closed.length}, skipped ${skipped.length}, from ${seenPrs.size} pull request(s).`);
  return { closed, skipped };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const releasePr = process.argv[2];
  const { GITHUB_TOKEN, GITHUB_REPOSITORY, DRY_RUN } = process.env;
  if (!/^\d+$/.test(releasePr ?? '') || !GITHUB_TOKEN || !GITHUB_REPOSITORY) {
    console.error('usage: GITHUB_TOKEN=... GITHUB_REPOSITORY=owner/name node scripts/close-released-issues.mjs <release-pr-number>');
    process.exit(2);
  }
  closeReleasedIssues({
    releasePr,
    repository: GITHUB_REPOSITORY,
    token: GITHUB_TOKEN,
    dryRun: DRY_RUN === '1',
  }).catch((e) => {
    console.error(`::error::${e.message}`);
    process.exit(1);
  });
}
