# Native editor QA from a clean checkout

The seven desktop scenarios require native Tauri IPC. A plain Vite/browser page
cannot execute them, and a fresh worktree has no compiled executable.

Build the exact revision in a disposable snapshot beneath Evidence:

```sh
python3 src-tauri/src/editor/qa_bootstrap.py \
  --evidence-root /Users/cortexuvula/Development/buzzercut/.omt3/evidence \
  --revision HEAD
```

This uses Python 3.12+, Git, npm and the installed Rust toolchain. It archives the
requested Git commit; uncommitted edits and another checkout's executables are
never substituted. npm dependencies, SvelteKit output, dist, FFmpeg sidecars,
Cargo caches/targets, temporary files, logs and the final native bundle are all
created beneath Evidence. The source worktree stays unchanged.

The bootstrap prints `QA_MANIFEST` followed by the manifest path. Its `revision`
must match the QA starting commit. `app_path` and `executable` are the real built
paths; do not assume `src-tauri/target/debug/buzzercut` exists in the QA checkout.
The app embeds the production frontend and needs no localhost:1420 server.

Run the manifest's `launch_command`, or:

```sh
python3 src-tauri/src/editor/qa_bootstrap.py \
  --manifest /absolute/evidence/native-qa-COMMIT/manifest.json \
  --launch --run-seconds 900
```

The launcher passes `BUZZERCUT_PROFILE_DIR` explicitly, including through macOS
LaunchServices. Settings, SQLite and media caches use the manifest's profile
directory; isolated webviews use nonpersistent browser storage. Each macOS QA
bundle has a revision-specific name and identifier to distinguish it from builds
in other worktrees.

`NATIVE_READY` reports the owned native process IDs. It confirms startup, not a
passed editor scenario: use the desktop automation tool to load fixture media
and perform each behavioral assertion and screenshot. Logs go to
`native-stdout.log`, `native-stderr.log` and `native-session.json`. The launcher
stops only its own processes when the app closes, the deadline expires, or the
launcher is interrupted. Keep the supervised launcher running while checking UI.

An interrupted build preserves its output and logs for diagnosis. Use a fresh
Evidence subdirectory to retry an incomplete build. A completed manifest can be
reused without rebuilding and without a Git checkout.
