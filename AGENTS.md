# Agent Guidelines

General rules for AI coding agents working in this repository. Project-specific
architecture, design and conventions are in [PROJECT.md](PROJECT.md) — read it before
making changes.

## Code quality gates

Every change must pass all of these before it is considered done:

- `cargo build --workspace` succeeds with **zero warnings**.
- `cargo clippy --workspace --all-targets` reports **zero warnings**.
- `cargo fmt --all -- --check` passes (run `cargo fmt --all` to fix).
- `cargo test --workspace` passes.

Do not silence warnings with `#[allow(...)]` to get past these gates. If an allow is
genuinely the right call, scope it as narrowly as possible and add a comment saying why.

## Writing code

- Keep changes focused on the task. Do not refactor, rename or reformat unrelated code.
- Follow the existing structure and style of the surrounding code.
- No `unwrap()`/`expect()` in non-test code on paths that can fail at runtime; propagate
  errors (`anyhow::Result` in application code, typed errors in library code).
  `expect()` is acceptable for true invariants, with a message stating the invariant.
- Every `unsafe` block gets a `// SAFETY:` comment explaining why it is sound.
- Prefer clear code over comments; comment the *why*, not the *what*.
- No dead code, commented-out code or placeholder `TODO`s without context.
- Add or update tests for logic that can be tested without a GUI or OS-specific state.

## Dependencies

- Ask before adding a new dependency. Prefer the standard library and crates already
  in use.
- Declare shared versions in the root `Cargo.toml` under `[workspace.dependencies]` and
  reference them with `.workspace = true`.
- Enable only the crate features that are actually needed.

## Verification

- Verify behaviour, not just compilation: run the program or tests that exercise the
  change.
- Report results honestly. If something could not be verified, say so explicitly; never
  claim a change works without having checked it.

## Git

- Do not commit, push, or rewrite history unless explicitly asked.
- Commit messages: short imperative summary line (≤ 72 chars), blank line, then a body
  explaining what and why.
- Never commit secrets, credentials, build output (`target/`) or editor/user-specific
  files.

## Communication

- Ask when requirements are ambiguous or a decision belongs to the user; otherwise pick
  the sensible default and state it.
- Keep documentation (`README.md`, `PROJECT.md`) in sync with the changes you make.
