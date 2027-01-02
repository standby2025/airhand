# Native Windows installer

From the repository root, on Windows with the x64 MSVC Rust toolchain, Visual
Studio C++ tools and redistributables, Node and stock Unicode NSIS 3:

```powershell
cargo build --manifest-path desktop/Cargo.toml --release --locked --bin airhand
node packaging/windows/build.mjs
```

`MAKENSIS` can point to `makensis.exe`. `AIRHAND_CRT_DIR` can point to a
matching `VC\Redist\MSVC\<version>\x64\Microsoft.VC143.CRT` (or newer)
directory if automatic detection fails. The package includes the release
CRT DLLs app-local, so neither an existing runtime nor a machine-wide runtime
install is required. Use a licensed redistributable toolchain. The transaction
helper is statically linked and compiled with `rustc`, independently of Cargo.

Input: `desktop/target/release/airhand.exe`. Version: `[workspace.package]` in
`desktop/Cargo.toml`. Output: `dist/Airhand_<version>_x64-setup.exe`.
**Release staging must rename it to `Airhand_<version>_windows-x64-setup.exe`
before computing or signing the update manifest.** That is the exact asset
name the updater expects, including prerelease suffixes.

`payload.txt` is the installation and removal allowlist. Packaging requires
neither optional driver downloads nor custom NSIS plug-ins. VDD, USB/IP and
ConPTY are installed on demand from their GitHub releases in
[Settings → Components](../../docs/usage.md#local-components).

## Scope and updates

The app ID is `app.airhand.desktop`. No live settings are stored beside the
installed program. The service uses `%ProgramData%\Airhand\host`; a user
installation uses `%LOCALAPPDATA%\Airhand\host`. Each holds `config.toml`
and an optional `privacy.png`. Setup never reads or changes per-user
`controller/` or `preferences/` data. The display driver has its own
`%ProgramData%\Airhand\VirtualDisplay` directory.
[Storage](../../docs/storage.md#desktop) · [存储](../../docs/storage.zh-CN.md#桌面版)

- Run normally to choose **all users** (UAC, Program Files, `Airhand` system
  service) or **just me** (no elevation, `%LOCALAPPDATA%\Programs\Airhand`,
  HKCU `Software\Airhand\UserInstall`). Explicitly elevated launches default
  to all users. To avoid running user-writable code as administrator, start
  per-user setup and removal unelevated as the owning user.
- `/AllUsers` or `/CurrentUser` selects a first-install scope. `/D=<absolute
  path>` must be last, unquoted, and point to a new or empty application
  directory (except a retained ConPTY package). Setup binds an existing installation via its 64-bit uninstall
  registration, machine first. Reinstall, upgrade and downgrade in place
  ignore scope and path overrides. To switch scope, uninstall first.
- `/P` shows progress and requests UAC for the machine phase if needed.
  `/S` is silent and requires prior elevation for all users (otherwise
  setup exits with `740`). `/R` requests launch, `/NS` skips new
  shortcuts. No installation mode installs, offers or upgrades components.
- Setup waits for its own UAC child. When that child requests a launch
  after installation or a completed rollback, the unelevated parent checks
  the machine registration, path and expected version again before opening
  the tray. Directly elevated setup delegates launch to the interactive
  shell when present. A rollback still reports installation failure.
- Setup never uninstalls to update. It stages the full payload on the
  destination volume. If this scope already has a `config.toml`, the staged
  app checks it read-only with `--check-host` or `--check-host-user`
  before the installed copy runs `--stop`. Setup backs up the final host
  files, swaps only owned program files, then runs `--install` or
  `--install-user`. Both commands recheck the live configuration before
  registration. Malformed TOML or an invalid `autostart` setting is an
  error, never a request to enable startup. Only the host account opens
  host DPAPI data. On failure, setup attempts to restore the previous
  files, registration, version and open tray. The transaction removes obsolete
  bundled VDD media and the old USB/IP license but leaves installed components alone.
- Only a hosting tray advertises the `Local\Airhand.Quit` event.
  Installed controller windows also close on upgrade, via individual
  process events, but do not cause the host to launch afterwards.
- `uninstall.exe` checks the recorded path, not just the preferred scope.
  Interactive removal requires choosing whether to keep this scope's host
  code and pairings for a reinstall. Choosing delete (also the default for
  `/S` or `/P`) removes only this scope's `config.toml` and `privacy.png`
  from the host directory. Either choice leaves per-user controller
  profiles and unknown files alone. Interactive removal offers separate,
  unchecked choices for installed components: Airhand's own VDD (machine
  scope only), system-wide USB/IP and the private ConPTY package.
  After successful unregistration a scope-specific `.airhand-unregistered`
  checkpoint records the data choice and lets the uninstaller finish even
  if the app and runtime are already gone. If deletion fails, release the
  locked file and retry the uninstall before reinstalling. Do not delete
  the checkpoint by hand.
  Reinstall for the same scope to reuse retained settings. The program
  directory may contain only the allowlisted retained ConPTY files.

If interrupted or unable to restore a locked file, setup refuses to overwrite
`.airhand-transaction`. In a maintenance window, protect the entire directory
as sensitive data. With Airhand stopped, verify the previous version, restore
only the displaced files from `old/` and the matching registration, or restore
a known-good snapshot. Do not blindly delete the backup. An interrupted
transaction is **not** automatically recovered after power loss.

## Validation

```powershell
# Isolated assertions and Rust tests, fake app commands only
node packaging/windows/test.mjs
# Also compile NSIS scripts offline with inert files
node packaging/windows/test.mjs --nsis-fixture
# Run the non-elevating handoff fixture and compile (never run) a real package
node packaging/windows/test.mjs desktop/target/release/airhand.exe
```

**Real upgrade QA — separate, disposable Windows 10/11 x64 VMs only.** The
checks above do not exercise UAC, service control, hardware or real upgrades.

1. Snapshot a clean VM without the VC runtime. Exercise fresh installs in
   both scopes, including an ordinary user, a split-token administrator,
   English and Simplified Chinese. Confirm startup, tray, console, shortcuts,
   Apps entry, no driver prompts, terminal and system ConPTY fallback.
   Check service image path, LocalSystem identity, protected directory ACLs
   and absence of a service in per-user mode.
2. Build two versions using the same host format. Install the first in
   each scope (including a custom directory with spaces). Pair test devices,
   change settings and privacy image, disable startup in Task Manager, and save
   an encrypted snapshot. Do not log secrets. Exercise the first build's
   signed update flow to the correctly named candidate; also test direct
   `/P`, `/S`, and same-version reinstall. Expect one Apps entry, unchanged
   location, scope, identities, pairings, pins, profile, image, startup
   choice and shortcuts. An open tray should return once as the signed-in
   user, not elevated; a closed one should stay closed. Repeat with two
   installed `--controller` windows and startup disabled, both with and
   without an open tray. Only a previously open tray should return. Verify
   reconnect. A malformed `config.toml` must fail before the host stops.
3. Confirm `/S` without required elevation returns `740` before stopping
   anything. Reject an unsafe `/D=` (outside Program Files for machine,
   protected root for user), junction, writable service subdirectory and
   stale uninstaller. Test competing setup, insufficient space, a locked
   payload and a deliberately failing registration in a test build. Verify
   failure codes, old version, data, service and tray restoration. Restore
   the snapshot between cases; also check an in-place version rollback.
4. Test component management, UAC decline and repeat runs on a separate
   suitable test machine. Check that unattended upgrades do not prompt.
   Uninstall each scope via Apps and silently. Check the correct startup
   record, service, shortcuts and owned files are removed, no foreign files
   or controller profiles are removed and only explicitly selected
   components are removed. Never remove another application's VDD.
5. Test each interactive data choice after both a fresh install and an
   in-place upgrade. Reinstall under the same account and scope. Check
   that only **Reinstall later** keeps the host code and previously paired
   controller access. Repeat with a locked DLL and retry the uninstall.
