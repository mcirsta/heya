---
name: heya-ship
description: Commit, push, run CI and deploy Heya locally. Use whenever asked to commit or push Heya work, get CI running or fix a CI failure, or install/update/restart the owner's local Heya (KDE menu entry). Mirrors CI locally before pushing so formatting, lint or test failures are caught first.
---

# Shipping Heya: commit, CI, local deploy

Commit, push and restart only when the owner asks for that step; when they do,
complete every step below that applies, in order, and report what each
established.

## 1. Mirror CI before committing

CI (`.github/workflows/linux.yml`) stops at the first failing step, in this
order. Run the same commands locally on the exact tree you will commit:

```sh
cargo fmt                       # then confirm:
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --no-default-features -- -D warnings
cargo test --locked
cargo test --locked --no-default-features
```

- `cargo test`/`clippy` do not check formatting; always run `cargo fmt`.
- CI pins Rust 1.99.1 (`RUSTUP_TOOLCHAIN`); the local Arch toolchain may be
  newer and its Clippy can miss lints CI enforces (for example
  `clippy::precedence` on `a << n | b`). There is no rustup here; write such
  expressions conservatively and treat a CI lint failure as a real finding.
- Run the long steps in the background; the full default suite takes a few
  minutes, the UI suite alone over a minute.
- macOS-only code (`#[cfg(target_os = "macos")]`, `src/platform/*.m`) is not
  compiled or linted on Linux; the macOS workflow (clippy `-D warnings` for
  `aarch64-apple-darwin`) is its first build. Read such code for common clippy
  lints before pushing (for example `if let Some(x) = r.ok()` →
  `if let Ok(x) = r`), say it is unbuilt, and always start the macOS workflow.

## 2. Commit unrelated work separately

- `git status` first. Uncommitted work that is not yours stays as it is unless
  the owner asks to commit it; then give it its own commit and message.
- Files touched by two features: split by hunk without interactive git. Take
  `git diff -U0 HEAD -- FILE`, apply only the chosen hunks to `git show
  HEAD:FILE` (in reverse order of start line, checking removed lines match),
  then stage that blob with `git hash-object -w` and
  `git update-index --cacheinfo MODE,BLOB,FILE`. Check what remains unstaged
  belongs to the other feature.
- Check a commit that is not the final tree builds on its own:
  `git checkout-index -a --prefix=SCRATCH/tree/` and, in that copy,
  `CARGO_TARGET_DIR=<repo>/target cargo check --all-targets --locked`
  (the shared target dir avoids rebuilding dependencies). Delete the copy.
- Messages follow the log: a short imperative title, a wrapped body saying what
  changed and what is not yet verified, then the attribution line required by
  the session.

## 3. Push and run CI

- Pushing runs the Linux workflow. On `main`, the macOS and Windows workflows
  should start by themselves when Linux completes (`workflow_run`), but have
  failed to: once Linux passes, check `gh run list --branch main` for both on
  that commit and start only a missing one. On other branches they run on pull requests; without one,
  start them with `gh workflow run macos.yml --ref BRANCH` and
  `gh workflow run windows.yml --ref BRANCH` (check `gh pr list --head BRANCH`).
- `gh run list --branch BRANCH` shows the runs and their commit. Report the
  run links. Watch only if the owner asks.
- On failure: `gh run view RUN --json jobs` for the failing step, then
  `gh run view RUN --log-failed`. Reproduce the step locally, fix, rerun all of
  step 1, commit the fix on top and push.

## 4. Deploy locally (KDE menu)

```sh
cargo build --release --locked
python3 scripts/install-desktop.py
cmp target/release/heya ~/.local/bin/heya
```

- The installer atomically replaces `~/.local/bin/heya`, the desktop entry
  `~/.local/share/applications/org.heya.Heya.desktop` and the icons. It keeps
  the existing WhatsApp-link default; pass `--set-whatsapp-default` only when
  asked.
- A running instance keeps the old build until restarted:
  `pgrep -af '^/home/.*/.local/bin/heya'`.

## 5. Restart the owner's instance (ask first)

- Ask before closing a running Heya: it may be in a call or recording.
- Once the owner agrees, `kill -TERM PID` runs the same bounded shutdown as
  closing the window (builds from 2 December 2026 on; older ones die at once).
  Send it once: a second signal ends Heya without finishing shutdown. Confirm
  with `pgrep` that it exited; allow up to about 40 seconds.
- Relaunch it the way Plasma launches menu apps, detached from the shell and
  logging to the journal, with the desktop entry's normal command (never
  `--offline`):

```sh
unit="app-org.heya.Heya@$(od -An -N4 -tx4 /dev/urandom | tr -d ' ').service"
systemd-run --user --unit="$unit" --slice=app.slice --collect \
  --description=Heya "$HOME/.local/bin/heya" --
```

- Verify: `cmp /proc/PID/exe target/release/heya` and
  `journalctl --user -u "$unit" -o cat` showing `Heya connection: Connected`.
  Do not quote message or account content from the journal.
