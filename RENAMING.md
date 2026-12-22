# Renaming the program (RustDesk -> Control Center)

This lists every place to touch when renaming the Windows (Sciter UI) build. The current name is `Control Center`; replace it with your own.

## 1. Required

| What | File | Notes |
|---|---|---|
| Internal app name | `libs/hbb_common/src/config.rs` line ~71, `APP_NAME` | Letters, digits, `-`, `_` and (on Windows) spaces. `validate_install_app_name` in `src/platform/mod.rs` allows spaces, and the install, service, registry and `taskkill` commands in `src/platform/windows.rs` quote the name. The file extension (`.controlcenter`) and URL scheme (`controlcenter://`) drop the spaces. This is a git submodule, so commit it inside `libs/hbb_common` too. |
| Exe file properties | `Cargo.toml`, `[package.metadata.winres]` | `ProductName`, `FileDescription`, `OriginalFilename`. Shown in Task Manager and file details. Spaces are fine here. |
| Exe name in the installer package | `target/install/<AppName>.exe` | Must equal `APP_NAME` + `.exe`. Name it that when packing, so the installer does not rely on its own rename step (it did not run in our testing). |
| Icons | `res/icon.ico`, `res/tray-icon.ico`, `flutter/windows/runner/resources/app_icon.ico` | `res/icon.ico` is embedded into the exe by `build.rs`. `res/tray-icon.ico` is the tray icon. The Flutter one is only for the Flutter build. |

Everything below follows from `APP_NAME` at runtime (via `crate::get_app_name()`), so no edit is needed:
install folder `C:\Program Files\<AppName>`, `<AppName>.exe`, service name and display name, Start Menu / desktop / startup shortcuts, uninstall registry entry, firewall rule names, window and tray titles, file extension `.<appname>`, tray mutex name.

## 2. Optional: still say "RustDesk" internally

These are not user-visible in normal use. Change them only if you want a full rebrand. Existing installs keep their old settings if you change registry or data paths, because the new name will look in a new place.

| What | Where |
|---|---|
| Registry path `SOFTWARE\RustDesk` | `src/platform/windows.rs` (~line 4628) |
| Staging dir `RustDesk\RustDeskCustomClientStaging` | `src/platform/windows.rs` (~line 2075) |
| Message text "RustDesk Output", "RustDesk service control failed" | `src/platform/windows.rs` (~lines 4063, 4243) |
| Helper exe `RuntimeBroker_rustdesk.exe` | `libs/portable/src/main.rs` and the `win_topmost_window` constants |
| Installer data prefix `rustdesk` | `libs/portable/src/main.rs` (`APP_PREFIX`, `VERIFIED_UPDATE_FILE_PREFIX`) and `libs/portable/generate.py` blob markers; keep both sides in sync |
| Cargo package and binary name `rustdesk` | `Cargo.toml` `[package]`, `build.py` `hbb_name` |
| `is_rustdesk()` check | `src/common.rs` (~line 1240) compares `APP_NAME` to `"RustDesk"`; the translation code uses it to swap the brand name in text |

## 3. Other targets (not part of the Windows installer)

- MSI installer: `res/msi/`
- Flutter UI: `flutter/` (app name, window titles, `pubspec.yaml`, Windows runner resources)
- Linux: `res/rustdesk.desktop`, `res/rustdesk.service`, `res/rpm*.spec`, `res/PKGBUILD`, the deb section in `build.py`
- macOS: `build.py` dmg section, `res/osx-dist.sh`
- Language files: `src/lang/*.rs` (brand text; most strings use the app name at runtime)

## 4. Build the Windows installer (Sciter UI)

Output: `Control Center-install.exe` in the repo root (the packer, renamed). Replace `Control Center` with your `APP_NAME` everywhere below.

### One-time setup

- Rust (MSVC toolchain) and Visual Studio Build Tools (C++).
- vcpkg at `C:\Users\<you>\vcpkg` with the dependencies installed (`vcpkg_installed/` exists in the repo once done).
- Python 3 and `pip install brotli`.
- `target/install/sciter.dll` (copy it from an earlier build or the Sciter SDK).

### Every build (Git Bash, from the repo root)

```sh
# 1. Tell cargo where vcpkg is
export VCPKG_ROOT="C:/Users/<you>/vcpkg"

# 2. Bake the UI files (src/ui/*) into the exe
python res/inline-sciter.py

# 3. Build the app (first build is slow, about 6+ minutes; later ones are faster)
cargo build --locked --release --features inline

# 4. Put the exe in the install folder under the app name
mkdir -p target/install
cp target/release/rustdesk.exe "target/install/Control Center.exe"

# 5. Pack the install folder. This also rebuilds the packer with the new data
cd libs/portable
python generate.py -f ../../target/install -o . -e "../../target/install/Control Center.exe"
cd ../..

# 6. Copy out the finished installer
cp target/release/rustdesk-portable-packer.exe "Control Center-install.exe"
```

### Notes

- Changed any `src/ui/*.tis`, `*.css` or `*.html`? Step 2 is required, or the exe keeps the old UI.
- Step 5 must run after step 4. Do not skip it: the installer is only the packer with the files embedded.
- Before testing, close all running copies and uninstall the old one, or the installer sees a stale `rustdesk.exe` or old-name files.
- `libs/portable/app_metadata.toml` and `data.bin` are build byproducts; do not commit them.
