# AGENTS.md

Contributor & AI-agent guide for **NodeDB Studio**. This is the single source of
truth for setup, commands, and conventions. (`CLAUDE.md` imports this file;
Cursor, Codex, Copilot, Gemini CLI, etc. read it directly.)

Keep this file accurate — if you change build/test commands or conventions,
update it in the same PR.

## What this is

NodeDB Studio is a **desktop GUI client for NodeDB**, built in Rust with
**Dioxus** (desktop). It is a separate repo from the NodeDB server.

- **Rust**: edition 2024, MSRV pinned in `Cargo.toml` (`rust-version`, currently 1.96).
- **UI**: Dioxus **0.7** with the `desktop` + `router` features.
- **Backend seam**: `nodedb-client` / `nodedb-types` (the typed Rust client).
  Views reach the backend only through `Rc<dyn Backend>` (`services/backend.rs`),
  composed of per-domain async traits (`services/*_data.rs`). Today
  `services/mock/` serves hardcoded data; `services/nodedb/` is the client-backed
  backend. It serves every screen Studio shows on NodeDB 0.7.2, and the
  capability flags in `state/caps/` hide the rest.
- **Serialization**: `sonic_rs` for any runtime JSON (display), `serde` derive on
  models. The wire format to the server is the client's concern (MessagePack).

This is a Cargo workspace; the app is the `nodedb-studio` member crate.

## Setup — local NodeDB dependency (optional)

`Cargo.toml` pins `nodedb-client` / `nodedb-types` to a version published on
crates.io, so a plain build needs no setup. To build against a local NodeDB
checkout, use a **gitignored** Cargo patch — never hardcode machine paths in
`Cargo.toml`.

Create `.cargo/config.toml` at the workspace root (already gitignored):

```toml
[patch.crates-io]
nodedb-client = { path = "../nodedb/nodedb-client" }
nodedb-types  = { path = "../nodedb/nodedb-types" }
```

Adjust the paths to your checkout. The version pinned in `Cargo.toml` must match
your local NodeDB workspace version (see its root `Cargo.toml`). If Cargo says
your toolchain is too old, run `rustup update stable`.

## Commands

```bash
cargo run -p nodedb-studio      # launch the desktop app (1440x900 window)
dx serve                        # optional: run with hot-reload (needs `dioxus-cli`)
cargo build --release           # release binary at target/release/nodedb-studio
scripts/screenshots.sh          # capture every screen, light + dark, to PNG (Linux + Xvfb)
scripts/package.sh              # build the macOS app and .dmg into target/package (needs `dioxus-cli`)

cargo fmt --all                 # format (CI gate runs `--check`; just run the plain form)
cargo clippy --workspace --all-targets --all-features -- -D warnings   # lints (warnings block merge)
cargo nextest run               # tests (use nextest, not `cargo test`)
cargo nextest run -E 'test(my_test_name)'                              # one test by name
```

Install the test runner once with `cargo install cargo-nextest --locked`.
There are no doctests today (the crate is a binary, no lib target), so
`cargo test --doc` is not part of the gate; add it if a library crate is introduced.

## Verify a change is done

Run these locally before pushing — they mirror CI and must all pass:

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo nextest run
```

For UI changes, also check the screen renders: `cargo run -p nodedb-studio`, or
`scripts/screenshots.sh` and read the PNGs. A new screen or overlay needs a scene in
`src/screenshots/scenes.rs`. Launch through `cargo run`: a bare debug or release
binary counts as a `dx` bundle and loads no stylesheet. Scenes live in
`src/screenshots/scenes.rs` and the per-area `*_scenes.rs` files.

## Backends

The real backend is the default and needs a NodeDB 0.7.2 server. The screenshot
scenes, and every test that mounts `App`, use the mock: put `BackendKind::Mock` in the root context.

Run the app on the mock's sample data, with no server:

```bash
NODEDB_STUDIO_BACKEND=mock cargo run -p nodedb-studio
```

`native` names the real backend. Any other value logs a warning and uses it too.

The native backend keeps saved connections in `connections.json` in the per-user
config directory, and each password or token in the OS keychain under the service
`nodedb-studio`. The file never holds a secret. The account string is a JSON array
of auth kind, user name, host, port and whether TLS is required
(`services/nodedb/saved.rs`). Every write reads the file again and changes one entry, so
two Studio windows keep each other's entries. A file that
cannot be parsed is never overwritten: the list errors until the user fixes it.
macOS asks for the login keychain password after every rebuild, because an
unsigned build gets a new signature each time. Use a throwaway login there.
`NodeDbConnectionService::default()` has no disk and no keychain, and the tests
use it. `PersistMode::Off` also gives the memory-only service, and is what a test
gets when it names no mode.

Saved queries and dashboards live in `library.json` in the same directory, filed
by connection, tenant and user (`services/nodedb/library.rs`). Read them
through `read_shelf` and change them through `change_shelf`, which locks the file.
The console history is never written. Files a user already has must keep reading:
`library_v1.json` is the first format, and a test reads it.

The live tests are `#[ignore]` and need a NodeDB 0.7.2 server:

```bash
NODEDB_PROBE_ADDR=host:port NODEDB_PROBE_USER=... NODEDB_PROBE_PASSWORD=... \
  cargo nextest run --run-ignored ignored-only -E 'test(live_)'
```

`.config/nextest.toml` runs every `live_` test one at a time: each one logs in,
and the server limits login attempts per IP per minute.

Shared SQL helpers (identifiers, quoted names, string literals) live in
`services/nodedb/sql.rs`.
Statements go through `NativeClient` in `services/nodedb/client.rs`, never
through `nodedb_client::NativeClient`: that one sends a statement again when the
answer is lost, so a write can run twice (`clippy.toml` enforces it).
A Studio-side refusal uses `StudioError::Refused`, and a feature the server
lacks uses `StudioError::Unsupported`, never a hand-built client error.

Rules from bugs found on a real server. The build checks the ones that name a test:

- **Send the text you checked.** Split the final statement again and refuse it
  when the parts differ, as `designer/apply.rs` does.
- **Refuse a filter the server reads differently.** Say why. Never show its
  empty answer as "no match".
- **Claim only what was read back.** When the server does not report a
  property, the screen says so. It never says "holds all" or "applied".
- **A lost answer is "unknown"**, never "failed".
- **An error text carries no statement to run** on an object Studio cannot show it
  made. The one exception is `UNDROP COLLECTION`.
- **Each source on a screen carries its own error.** One bad source does not
  empty the others.
- **A task that outlives its dialog or form** checks that the same form is
  still open before it writes there.
- **A `spawn_forever` task never uses a `use_signal` of its page**, which can be
  gone by then. It writes to root-scope state (`tests/seam_discipline.rs`).
- **A grant or token goes only to the server that issued it**
  (`services/nodedb/auth/tests.rs`).
- **No `.await` between a session swap and the return of `connect`.**
- **A secret travels in `Secret`** (`models/admin/password.rs`), never in a
  `String` that a derived `Debug` prints (`tests/seam_discipline.rs`).
- **Only the Designer builds a `CREATE COLLECTION`.** Over a dropped name it
  deletes that collection's data (`tests/seam_discipline.rs`).
- **A bug found becomes a check**: a lint, a test or a type. A line here comes last.

## Project structure

```
nodedb-studio/src/
  main.rs        desktop launch + window config (Config / WindowBuilder)
  app.rs         root App: context providers + connected/disconnected state machine
  routes/        Route enum, typed tab segments (tabs.rs), sidebar destinations, StudioLayout
  components/    reusable chrome (sidebar, header, footer, panel, tabs, view menu, popovers, …)
  views/         one module per routed screen (explorer, query, events, cluster, admin, …)
  modals/        modal bodies + the ModalHost
  state/         live UI state as Dioxus signals; workspace panel layout + persistence
  models/        typed domain data (prefix groups are subdirectories, e.g. models/admin/)
  services/      Backend seam: per-domain traits, mock/ impl, nodedb/ client-backed impl (explorer/, admin/, workbench/ are subdirectories)
  data/mock/     ALL hardcoded mock data, in one place
  screenshots/   scene runner + WebKitGTK capture (`screenshots` feature, Linux only)
assets/             tokens.css (design tokens, light + dark), shared sheets, one sheet per area
icons/              app icon: icon.svg is the source of icon.icns and icon.png
Dioxus.toml         bundle identity and icon, read only by `dx bundle`
scripts/            macOS packaging; screenshot capture + PR diff report (CI: .github/workflows/screenshots.yml)
```

## Code style & conventions

### Rust

- **No `.unwrap()` / `.expect()` / `panic!` in non-test code.** Use typed
  `thiserror` errors and propagate with `?`. Never `Result<T, String>`.
- **Module roots (`mod.rs`) contain only `pub mod` / `pub use`** — no logic, no
  type definitions. Put the module's code in a sibling file (e.g. `view.rs`).
- **Files stay under 500 lines** of non-test code — split by concern first.
- Use **`nodedb_types::Value`** for values that come from / go to the database.
- **`sonic_rs` for runtime JSON**, never `serde_json`. Carry data as native typed
  values; serialize to JSON only at the view boundary, for display.
- Naming: `UpperCamelCase` types, `snake_case` fns/modules. No `get_` prefix.
- Do **not** write `_ =>` catch-alls on exhaustive domain enums — let the compiler
  flag every site that needs updating.

### Dioxus 0.7

- Components are `PascalCase` `#[component]` functions returning `Element`.
- **State**: `use_signal` (signals are `Copy`). Subscribe with `.read()`; use
  **`.peek()`** in event handlers and when reading + writing the same signal.
  **Never hold a `.read()`/`.write()` guard across an `.await`.** Prefer
  `use_context`/`provide_context` over global statics.
- **Lists need stable keys** (`key: "{item.id}"`) — never the array index.
- Use inline format strings in attributes/text (`"{value}"`); avoid redundant
  closures over existing handlers.
- **Focus and Esc live in one script** (`FOCUS` in `app.rs`), because WebKit
  leaves gaps. Mark the first field of a dialog `autofocus`. Put a menu
  (`.popover`) beside its button in one `anchor`, with `aria-haspopup` or
  `aria-expanded` on the button, and let a second click close it. Esc then
  works with no handler of its own.
- **Scope a screen's styles under its own class** (`.designer-page .inspector`):
  every sheet loads on every screen.
- **Forms submit by default in 0.7** — call `e.prevent_default()` in `onsubmit`.
- **Never block the main thread.** CPU work → `std::thread::spawn`; async IO →
  `use_resource`; event-handler tasks → `spawn_forever` (never scope-bound
  `spawn(` or `use_action` in views, components, or modals).
- Views, components, and modals read data only through the `Backend` seam, never
  `data::mock` or `services::mock`; connect through `apply_connect`.
  `tests/seam_discipline.rs` enforces both.
  Write results back into a signal.
- Keep business/state logic in plain Rust (`state/`, `services/`, `data/`) so it
  is testable without a renderer.

## Testing

- **Unit tests** inline: `#[cfg(test)] mod tests { … }` (can reach private items).
- **Integration tests** in `tests/`, public API only; shared helpers in
  `tests/common/mod.rs` (not `tests/common.rs`).
- Render-level checks: `dioxus_ssr::render_element(...)` to assert on output
  without a window.

## Git, commits & PRs

- **Conventional Commits**: `feat|fix|perf|refactor|test|docs|chore(scope): summary`.
  One logical change per commit.
- Branch from `main`; keep PRs small and focused (open an issue first for large
  changes). A PR must pass fmt, clippy, and nextest before review.

## Boundaries

**Always**
- Run fmt + clippy + nextest before pushing.
- Keep machine-specific paths in the gitignored `.cargo/config.toml`, not in `Cargo.toml`.

**Ask first**
- Adding a new dependency, or bumping the Dioxus / Rust version.
- Adding a new top-level module or changing the `Backend` seam's shape.

**Never**
- Commit secrets, credentials, or `.cargo/config.toml`.
- Use `.unwrap()`/`.expect()`/`panic!` in non-test code, or `serde_json` for JSON.
- Submit AI-generated code you have not read and understood.
