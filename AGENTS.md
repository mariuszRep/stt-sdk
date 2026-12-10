# AGENTS.md — STT SDK

This repo owns `@open-vibe-ai/stt-sdk`: the normalized provider-communication client
contract (TypeScript, published to npm).

## Which checkout am I in?

This repo exists TWICE on disk, as two git worktrees sharing one object database:

```
Projects/stt-sdk              standalone clone      branch: main
Projects/voice-typer/stt-sdk  linked worktree       branch: voice-typer-windows   ← dev happens here
```

`voice-typer-windows` is the integration branch in ALL THREE repos — same name in
stt-sdk, stt-server and whisper-vibes. There is no per-repo variant such as
"stt-sdk-windows"; if you are looking for one, it does not exist.

Decide from your working path, never from which branch looks newer or has more commits:
  path contains /voice-typer/  → use this worktree, on the branch already checked out
  path does NOT                → use this clone's own `main`

The two are normally on DIFFERENT commits. Committing to the wrong one makes the work
invisible to the other and is expensive to reconcile — see the 2026-08-30 incident in
this repo's history.

Ignore these stale local branches, they are not part of the flow:
`feat/bootstrap-sdk-and-provider-contract`
Confirm state before any cross-repo work: `../whisper-vibes/scripts/vt/check-worktrees.sh`

## Read Order

1. The vision in `.project/visions/` (via the workspace-graph MCP) and the working rules at the end of this file
2. `AGENTS.md` (this file)
3. Relevant `.projectflows/goals/<status>/<goal-slug>/GOAL.md`
4. Relevant source files

The workspace root's `../AGENTS.md` matters only when a change spans repos (e.g. a gitlink
bump or the cross-repo train) — everything below is self-contained for this repo.

## Boundaries

| Owns | Must not own |
|---|---|
| Provider discovery, capabilities, models, batch/streaming transcription, transcript events, timestamps, structured errors — one `SttProvider` contract for local runtimes and cloud APIs; the model registry (`/registry`: one list of every model with local/cloud and task flags, JSON Schema, adapters, built-in provider and known cloud model data) and `SttServerManagement`, the client of stt-server's model-manager API (it calls the server; the server installs) | Hardware detection, provider/model install, process start/stop, runtime supervision (all `stt-server`); any dependency on `stt-server` |

`stt-server` may consume this package as a published, versioned npm library — never SDK
source by repository-relative path.

## Project Rules

- Keep local-runtime providers and cloud providers behind the same normalized
  `SttProvider` contract.
- Additive changes to the provider contract are backward compatible within a major
  version; breaking changes need a new major version and an explicit migration path.
- The published tarball must contain `dist/`, `README.md`, and `LICENSE` only —
  `npm run verify:consumer` audits for `src/`, `test/`, `scripts/`, `.projectflows`,
  env, and credential files and fails if any leak in.

## Verify Commands

```bash
npm run typecheck        # tsc --noEmit
npm run build            # tsup -> dist/ (esm + cjs + dts)
npm run test             # vitest run
npm run verify:consumer  # packs tarball, installs into a blank consumer fixture,
                         # typechecks ESM + CJS entry points, audits tarball contents
```

`verify:consumer` is the real release gate — run it before any version bump.

## Build, test, release

This repo ships a library, not binaries — there is deliberately **no** `candidate-*.yml`.
`ci.yml` IS the UAT pipeline: it validates and packs the npm tarball that production later
publishes unchanged, storing it in a private draft GitHub Release rather than quota-backed
Actions artifact storage. It has no npm OIDC permission, so it cannot publish to npm.

```
push to voice-typer-windows ──▶ a draft PR titled "vX.Y.Z" stays open (ensure-pr.yml
                                opens one if none exists) — build/test happens locally
                                first (Verify Commands above); ci.yml is dispatch-only,
                                it's also the on-demand cloud check: npm run vt -- sdk uat
merge PR ─────────────────────▶ main is now releasable; nothing runs automatically
tag the tested SHA ───────────▶ release.yml verifies/downloads the UAT tarball and publishes
                                that exact package via OIDC, then creates the GitHub release
```

1. Push to `voice-typer-windows`, test locally, then `npm run vt -- sdk uat` from
   `voice-typer/` root when you want the cloud environment to confirm it too — `ci.yml`
   doesn't run on its own. No version-ahead check blocks a push/merge; it's fine to
   build/test the same version repeatedly.
2. Merge the PR to `main`.
3. On an explicit release instruction only:
   `git tag vX.Y.Z <tested-sha>` → `git push origin vX.Y.Z`.
   `release.yml` downloads and checksum-verifies the package from the successful UAT run;
   it does not repack. `npm publish` itself refuses to
   publish over an already-published version, so the real safety net is at this step, not
   earlier ones. Right after, it auto-bumps the next patch version back onto
   `voice-typer-windows` — rarely something to do by hand.
4. Rollback: `npm deprecate` the bad version, or run a new UAT and tag a new version on a
   known-good commit.

## Documentation Rule

Durable product direction belongs in the vision in `.project/visions/`; ways of working belong in this file.
Executable work belongs in `.projectflows/goals/<status>/<goal-slug>/GOAL.md`.
Do not maintain separate roadmap/status documents unless explicitly requested.

## Working rules

- Every adapter maps to the one common contract; no provider-specific types leak to apps.
- No hardware detection, installation, download, or process supervision code.
- Keep compatibility within a major; deprecate first, remove at the next major (LocalRuntimeProvider family goes at 1.0).
- Every release gets a CHANGELOG entry (Added / Changed / Breaking / Fixed / Deprecated).
- npm publishing needs GitHub Actions: ask the owner before releasing.
- Prefer OpenAI field names for any new field.
