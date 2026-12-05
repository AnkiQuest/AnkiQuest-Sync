# AnkiQuest-Sync

Keeps AnkiQuest's forks up to date with upstream, once a day and on demand
(Actions, "Sync forks with upstream", Run workflow).

| Fork (default branch) | Upstream |
|---|---|
| AnkiQuest/AnkiQuest-Android | ankidroid/Anki-Android `main` |
| AnkiQuest/AnkiQuest-Anki | ankitects/anki `main` |
| AnkiQuest/Anki-Android-Backend | ankidroid/Anki-Android-Backend `main` |
| AnkiQuest/garmanki | sypianski/garmanki `master` |
| AnkiQuest/ankidroid-mcp | ankimcp/ankidroid-mcp `main` |
| AnkiQuest/AnkiconnectAndroid | KamWithK/AnkiconnectAndroid `master` |
| AnkiQuest/anki-core-i18n | ankitects/anki-core-i18n `main` |
| AnkiQuest/anki-desktop-ftl | ankitects/anki-desktop-ftl `main` |

Each fork's default branch carries upstream plus our changes. The `sync` job
merges upstream's branch into `sync/<owner>/<repo>` on the fork and opens one
pull request from it, `chore(sync): merge upstream <owner>/<repo> at <commit>`.
Later runs merge newer upstream commits into the same branch and update that
pull request; it stays open until merged.

- **Conflicts** never stop the merge. Conflicting files are committed with
  their markers and submodules keep our commit; the pull request lists both
  and opens as a draft. Fix them on the `sync/...` branch and push. The next
  run adds to the branch and rewrites the list.
- **Merging**: with a merge commit, outside the merge queue (the queue
  squashes), so the fork keeps upstream's history.
- **AGENTS.md**: the merge writes `AGENTS.md` and `CLAUDE.md` as the `agents`
  job does, with the "Upstream guidance" section taken from the merged
  upstream commit. When upstream changes its own `CLAUDE.md` or `AGENTS.md`,
  the pull request says so.

The forks are listed in `forks.json`, read by `sync.yml` and `agents.yml`. The
logic is `tools/fork-sync`, a Rust tool tested by the `check` workflow
(`cargo test` in `tools/fork-sync`); the workflows only call `gh` and `git`
around it.

## AGENTS.md

The `agents` job (`.github/workflows/agents.yml`) writes each repository's
`AGENTS.md` from [AnkiQuest-Agents](https://github.com/AnkiQuest/AnkiQuest-Agents):
`shared.md`, a blank line, `repos/<repository>.md`. A fork's `AGENTS.md` ends
with an "Upstream guidance" section: upstream's own `CLAUDE.md` and
`AGENTS.md`, verbatim, at the upstream commit the fork last merged (files that
only point at another, such as `@AGENTS.md` or a symlink, and duplicates are
left out), introduced by AnkiQuest-Agents' `upstream.md`. The forks are those
in `forks.json`; `fork-sync agents ... merged` finds the commit (the merge base
of the fork's branch and upstream's) and reads the files through the GitHub
API. The `sync` job writes the same section when it merges that commit, so this
job changes it only when `upstream.md` changes or a branch's copy is out of
date (edited by hand, or written in an older format); new upstream text
arrives with the sync pull request. `CLAUDE.md` is
`@AGENTS.md` in every repository. Where either differs, it commits both,
`chore(agents): update AGENTS.md from AnkiQuest-Agents`, and pushes the commit
straight to the default branch as a fast-forward: the rules were reviewed in
AnkiQuest-Agents, so nobody reviews or merges it again, and the token's
account bypasses the branch's ruleset. See "Landing" below. It runs daily, on
demand, and on a `repository_dispatch` of type `agents-changed`, which
AnkiQuest-Agents sends when its default branch changes. The repositories are
the `TARGETS` list in that workflow; `AGENTS.md` lives on each one's default
branch, read from GitHub.

## Art releases

The `art` job (`.github/workflows/art.yml`) keeps every repository that uses
companion art on the latest Art release. Releases come from
[AnkiQuest/ankiquest.github.io](https://github.com/AnkiQuest/ankiquest.github.io),
which carries on the `art-<N>` numbering of
[AnkiQuest-Art](https://github.com/AnkiQuest/AnkiQuest-Art), where Art lived
before; the job takes the highest tag of either (`ART_REPOS`). The repositories are listed in `art-consumers.json`: AnkiQuest-Server,
AnkiQuest-Desktop, AnkiQuest-Android and AnkiQuest.github.io.

Each carries the pin file `ankiquest-art.json` at its root: the
`repository` that published the release (none means AnkiQuest-Art), its
`tag`, the Art `commit` it was built from, and the SHA-256 of every release
asset (`android-drawables.zip`, `addon-art.zip`, `masters.zip`,
`archive.zip`, `manifest.json`, `poses.json`) and, from the releases that
publish companion packs, of `packs.json` and every `pack-<id>.zip` (the app
bundles or downloads them). Every release publishes its own
pin file as an asset, listed in its `SHA256SUMS`. A repository reads the
entries it needs and checks each asset's hash before using it; before the
first release its file may have `"tag": null`.

The job downloads the release's `ankiquest-art.json` and `SHA256SUMS`, checks
the pin file against them, and compares it byte for byte with each
repository's copy on its default branch (a missing file differs). Where it
differs, it commits only that file, `chore(art): use Art release <tag>`, and
pushes it straight to the default branch, as the `agents` job does: the art was
reviewed in the repository that released it. A fallback pull request (see "Landing") lists the
old and new tag, the Art compare link and the asset hashes that changed.

It runs on a `repository_dispatch` of type `art-released` with client payload
`{"tag": "art-<N>", "repository": "<owner>/<name>"}`, which the release
workflow sends after publishing (no repository means AnkiQuest-Art); daily, taking the latest `art-<N>` release; and on demand, with an
optional tag. One run at a time, never cancelled. The logic is
`tools/art-pin`, a Rust tool tested by the `check` workflow
(`cargo test` in `tools/art-pin`).

## Watched sources

The watch follows JSchoreels’ Anki fork and its strings, the official FSRS
library, kuma3’s RWKV core and backend, and new upstream backend versions.
Each entry in `watched.json` has a `mode` that selects how it is updated.

| Mode | Sources | What happens | Reviewed |
|---|---|---|---|
| `merge` | kuma3's backend `rwkv` (AnkiQuest/Anki-Android-Backend); JSchoreels/anki-core-i18n `fsrs7-i18n` (AnkiQuest/anki-core-i18n) | The `sync` job merges it like an upstream on `sync/<owner>/<repo>-<ref>`. The fork keeps its `AGENTS.md`. | The target branch records which commits have landed. |
| `pin` | open-spaced-repetition/fsrs-rs `main` (`fsrs` in AnkiQuest-Anki's `Cargo.toml`) | The `watch` job moves the `rev` in `Cargo.toml` to the source's head, runs `cargo update -p <package>`, pushes `sync/<owner>/<repo>-<ref>` and opens or updates one pull request, `chore(deps): bump <package> to <owner>/<repo> <commit>`. With that pull request open, it adds to its branch, so fixes pushed there stay. | The commit the fork's default branch pins. No `reviewed` field. |
| `history` | JSchoreels/anki `main` and kuma3's core `rwkv` | The watcher reconstructs the complete eligible Git history, then opens a draft for review. | A merge commit preserves the filtered ancestry and its checkpoint. Closing the draft without merging stops that source. |
| `port` | ankidroid/Anki-Android-Backend's version | A new upstream release opens or updates an issue in the fork it feeds. A fork with issues disabled gets its issue in AnkiQuest-Sync. | After porting or skipping the update, set `reviewed` to the reported version. The next run closes the issue. |

Both scheduler forks contain trained models without redistribution rights.
On the first import and every subsequent update, `history` reconstructs
eligible source trees from their common upstream history with the target.
The source object store stays separate from the publishing clone. Known
model object IDs are excluded throughout the history, including older
versions. An unreviewed model path or binary stops that source for
inspection. The watcher checks remote object metadata and source content
before writing new objects to the publishing clone.
Contributors keep their names, author dates and valid co-author credits.
The draft identifies malformed credits that were omitted. Common upstream
commits and previously reconstructed shared fork ancestry keep their identity.

The watcher proposes the result against a specific target commit. For a
clean merge, its draft includes that target and the filtered source as
parents. For a conflict, the draft carries the filtered source side.
Resolve the conflict against the target, verify the result, and use
**Create a merge commit**. Squashing or rebasing loses the ancestry the
next update checks. A pending draft keeps its original revisions and any
human edits. A closed draft must be reopened or its reviewed history
explicitly restored before another draft can be opened.

The initial source revision comes from `reviewed` in `watched.json`.
The accepted checkpoint at
`.ankiquest/source-ports/history/<source-owner>/<source-repo>.json`
records its filter version, source revisions, protected target revision
and filtered commits. The watcher verifies the accepted filtered tip is
reachable from the target and that the source still descends from the
recorded revision. An older patch checkpoint cannot skip the first import.
If the source changes the watcher's own metadata, its draft is held for inspection.

The first desktop import from `JSchoreels/anki` must be reviewed and
merged into the protected target before the first mobile draft opens.
Compare each initial draft with the scheduler code already carried by
AnkiQuest-Anki and review the remaining differences.
The mobile entry's `bootstrap_after` enforces that order and lets both
forks share the same filtered ancestors. Once both checkpoints have
landed, subsequent updates follow their own source revisions independently.

To preview the same proposal, use a separate donor object store and a complete
checkout of the trusted target at the commit you want to review:

```text
source-watch preview-history <donor> <trusted-target> <recorded-source-sha> <source-tip-sha> <owner/repo> [previous-filtered-sha]
```

The command prints the proposal's Git ID. Its objects are available in the
target for inspection while its refs, index and working tree stay in place.
The checkpoint identifies both the original and the corresponding filtered
commits. A reconstructed commit also records its source in its
`Filtered-from` trailer. When workflows differ, the preview lists the
changed paths and both held tree IDs. It compares the
actual proposed branch with the protected target. A conflicting draft can
inherit an older source workflow even if the latest source change only
edits scheduler code.

### Reviewing workflow changes before a push

When the proposed branch has the same `.github` and `.gitmodules` as the
target's current default branch, the watcher opens the draft automatically.
When either differs, it holds that source before pushing or opening the
draft. Other sources continue. GitHub can run workflows on a branch push,
they run the actions and scripts under `.github`, and CI checks out the
submodules `.gitmodules` names. The record's tree ID covers both paths:
`git ls-tree <rev> -- .github .gitmodules | git mktree`.

1. Read the watch job summary for the changed paths, both workflow tree
   IDs and the exact revisions. Run `preview-history` with that source
   range and proposal base. In the target checkout, inspect
   `git diff --no-ext-diff --no-textconv --no-renames <protected-commit> <proposed-commit> -- .github .gitmodules`.
   For a conflict, this compares the source side that would be pushed.
   The value `absent` means both paths are missing.
2. Open a PR in AnkiQuest-Sync that writes the JSON record from the summary
   to `workflow-reviews/<target-owner>/<target-repo>/<source-owner>/<source-repo>.json`.
   Include the workflow diff for the reviewer. The record names both repositories
   and the exact old and new workflow trees.
3. A different maintainer with write access reviews the workflow diff and
   approves the record PR's final commit. Merge the PR into Sync's default
   branch and rerun **Sync forks with upstream**, or wait for the next run.
   The job checks GitHub's review and the record on both the approved commit
   and the current default branch. A direct edit or a dismissed approval
   leaves the source waiting.

A change to either workflow tree needs a new review. An interrupted run
checks the current target before opening a draft from an existing branch.
A manual dispatch uses the watcher from Sync's default branch.

A `merge`, `pin`, `draft` or `history` entry closes an issue left from when it was ported.
The `merge` mode applies to kuma3's backend and JSchoreels' strings. Every source is
checked even when one fails, and the job names every failed source.
The logic is `tools/source-watch` (also the `sync` job's matrix, `source-watch
matrix forks.json watched.json`), a Rust tool tested by the `check` workflow.

## Landing

`source-watch land` puts the `agents` and `art` jobs' files on each
repository's default branch:

1. It clones the default branch; if it already has the files, nothing
   happens (an open fallback pull request is closed).
2. It commits them, as `github-actions[bot]` like the jobs' other commits,
   and pushes the commit to the default branch as a plain fast-forward.
3. If the push is refused (the token's account isn't a bypass actor yet, or
   the branch moved), it clones the latest branch and tries once more. It
   skips that retry if the files themselves changed meanwhile.
4. Refused again, it pushes the commit to the fallback branch (`agents-sync`,
   `art-release`) and opens or updates one pull request from it with
   auto-merge on: it squash-merges, or joins the merge queue, once the
   branch's rules are met. The job summary says the push was refused and why.
5. Auto-merge waits for any approval the ruleset requires, and nobody
   reviews these pull requests. So when a later run finds the pull request
   still carrying the same files and every check passed, it merges it with
   `gh pr merge --admin`: the token's account bypasses the ruleset for pull
   requests. Pending or failed checks leave it open. The jobs run every
   three hours, so a pull request waits at most that long after its checks.

Nothing is force-pushed, and the default branch is never deleted or rewritten.
Once a push lands, an open fallback pull request is closed.

## Mirrors

Some branches of ours mirror a source branch: AnkiQuest-Android's
`upstream-main` is ankidroid/Anki-Android `main`, the base of the
`upstream/*` branches proposed to AnkiDroid. They are listed in
`mirrors.json` (`source`, `ref`, `target`, `branch`, `why`). The `mirror` job
in `sync.yml` pushes each one to the source's commit directly, without a pull
request. It never forces the push and never writes a default branch (`master`
and `main` are refused, and so is whatever branch the target's `HEAD` names).
If the source was force-pushed or someone pushed to the mirror, the job fails
naming the mirror and leaves the branch as it is; reset it by hand. A
missing mirror is created. The logic is `source-watch mirror` in
`tools/source-watch`.

## Token

Needs the secret `FORK_SYNC_TOKEN`: a fine-grained token for the AnkiQuest
organisation with Contents, Workflows, Pull requests and Issues read and write
on the eight forks (the `sync` job pushes upstream and watched sources' commits,
which may change workflows, to `sync/...` branches; the `watch` job pushes pin
branches and opens their pull requests in the `pin` entries' targets), Contents and Pull requests read
and write on the other repositories in `TARGETS` and in `art-consumers.json`, and Contents read on
AnkiQuest-Agents and AnkiQuest-Art. The `watch` job writes AnkiQuest-Sync's own
issues with the job's `GITHUB_TOKEN`.

- **Mirrors**: Contents and Workflows write on each target in `mirrors.json`
  (the mirrored upstream commits may change workflows); the forks
  already have both.
- **Landing**: Contents write on every repository in `TARGETS` and
  `art-consumers.json` (already granted), and the token's account must be a
  bypass actor, with mode "always" so direct pushes pass, of each of those
  repositories' default-branch ruleset. Repositories without a ruleset need
  nothing. With the bypass in mode "pull_request", or without it, the push is
  refused and the fallback pull request is used: that needs Pull requests
  write (already granted). A later run merges it past the review rule once
  its checks pass, which needs the bypass in either mode.

## Licence

AGPL-3.0-or-later ([LICENSE](LICENSE)).
