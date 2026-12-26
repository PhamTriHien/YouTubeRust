# Deploy & Auto-Update Guide

Reference for versioning, building, verifying, releasing, and maintaining in-app auto-updates for **YouTubeRust** (`PhamTriHien/YouTubeRust`).

---

## 1. Version Bump Checklist

All four files below must advance together in the same release commit before creating or pushing a `vX.Y.Z` tag:

| File | Fields to Update | Example (`0.1.7` -> `0.1.8`) |
| :--- | :--- | :--- |
| `Cargo.toml` | `[workspace.package].version` | `version = "0.1.8"` |
| `Cargo.lock` | Workspace crate entries (`yt-app`, `yt-core`, `yt-proxy`, `yt-services`, `yt-store`) | Sync via `cargo check --workspace --offline` |
| `android/app/build.gradle.kts` | `android.defaultConfig.versionCode` (+1 monotonic integer) & `versionName` | `versionCode = 9`, `versionName = "0.1.8"` |
| `.github/workflows/release.yml` | `on.workflow_dispatch.inputs.tag.description` & `default`, plus `jobs.prepare` fallback `TAG` | `"Release tag (e.g. v0.1.8)"`, `default: "v0.1.8"`, `'v0.1.8'` |

> [!IMPORTANT]
> Android requires `versionCode` to increase strictly monotonically across releases (`8 -> 9 -> 10`). Never decrement or reuse a `versionCode` for an already-distributed APK, or Android package upgrades will be rejected.

---

## 2. Automated Multi-Platform Release Pipeline (`.github/workflows/release.yml`)

### Triggers & Permissions

- **Tag push:** `push.tags: ["v*"]` (for example `v0.1.7`).
- **Manual dispatch:** `workflow_dispatch` with optional `tag` input (defaults to the configured release tag in `release.yml`).
- **Job permissions:** `contents: write`, `id-token: write`, `attestations: write`.

### Pipeline Jobs

1. **`prepare` (`ubuntu-latest`)**
   - Resolves `tag` (`github.ref_name` on tag pushes, or `inputs.tag` / fallback tag on `workflow_dispatch`) and strips the leading `v` to expose `version`.
2. **`build-windows` (`windows-latest`)**
   - Runs `cargo build --release --bin yt-desktop -p yt-desktop`.
   - Fetches and SHA-256 verifies pinned `libmpv-2.dll`.
   - Stages `target\release\yt-desktop.exe` as `YouTubeRust.exe` alongside `libmpv-2.dll` and `LICENSE.txt`.
   - Signs `YouTubeRust.exe` with `signtool.exe` (`/fd SHA256 /tr http://timestamp.digicert.com /td SHA256`) when `WINDOWS_CERT_PFX_BASE64` and `WINDOWS_CERT_PASSWORD` are configured.
   - Packages `YouTubeRust-${RELEASE_TAG}-windows-x86_64.zip`.
3. **`build-linux` (`ubuntu-24.04`)**
   - Installs OpenGL/X11/Wayland/xkbcommon/OpenSSL development packages (no WebKit2GTK dependency).
   - Runs `cargo build --release --bin yt-desktop -p yt-desktop` and generates `youtuberust.png` (`256x256`) and `youtuberust.desktop`.
   - Packages both:
     - `YouTubeRust-${RELEASE_TAG}-linux-x86_64.tar.gz` (`youtuberust`, `youtuberust.desktop`, `youtuberust.png`, `LICENSE`)
     - `YouTubeRust-${RELEASE_TAG}-linux-x86_64.deb` (package `youtuberust`, arch `amd64`, installs binary to `/usr/bin/youtuberust`, depends on `libmpv2`, `libgl1`, `libxkbcommon0`).
4. **`build-macos` (`macos-15-intel` for both `arm64` and `x86_64`)**
   - Downloads and SHA-256 verifies pinned prebuilt `libmpv` dylibs (`media-kit/libmpv-darwin-build` `v0.7.3`) for `arm64` and `amd64`.
   - Targets `aarch64-apple-darwin` and `x86_64-apple-darwin` with `MACOSX_DEPLOYMENT_TARGET=11.0`.
   - Builds `cargo build --release --bin yt-desktop -p yt-desktop --target <target>`, assembles `YouTubeRust.app` (`CFBundleIdentifier: dev.youtuberust.app`), bundles `libmpv.dylib` (`libmpv.2.dylib` symlink) and its transitive dylibs into `Contents/Frameworks/` with `@loader_path` / `@executable_path/../Frameworks` rpaths, generates `AppIcon.icns`, signs all bundled frameworks and the app bundle with Developer ID or ad-hoc (`codesign --force --deep --sign -`), and verifies `libmpv` ABI exports.
   - Builds `YouTubeRust-${RELEASE_TAG}-macos-${MACOS_ARCH}.dmg` (`hdiutil create ... -format UDZO`), then optionally notarizes (`xcrun notarytool submit --wait`) and staples (`xcrun stapler staple`) when Apple credentials are configured.
5. **`build-android` (`ubuntu-24.04`)**
   - Uses Temurin Java 21, Gradle `8.12.1`, Rust target `aarch64-linux-android`, and NDK `aarch64-linux-android26-clang` / `llvm-ar`.
   - Builds `cargo build --release --lib --target aarch64-linux-android --no-default-features --features mobile -p yt-app` and copies `libyt_app.so` into `android/app/src/main/jniLibs/arm64-v8a/libyt_app.so`.
   - Decodes `ANDROID_KEYSTORE_BASE64` (required) and runs `gradle -p android assembleRelease --no-daemon`, enabling v1/v2/v3 APK signing.
   - Verifies the signed output with `apksigner verify --verbose` and uploads `YouTubeRust-${RELEASE_TAG}-android-arm64.apk`.
6. **`build-ios` (`macos-15-intel`)**
   - Targets `aarch64-apple-ios` with `IPHONEOS_DEPLOYMENT_TARGET=15.0` and builds `cargo build --release --bin yt-app --target aarch64-apple-ios --no-default-features --features mobile -p yt-app`.
   - Assembles `Payload/YouTubeRust.app` (`CFBundleIdentifier: dev.youtuberust.app`), signs with `IOS_CERT_P12_BASE64` + `IOS_SIGN_IDENTITY` + `IOS_PROVISIONING_PROFILE_BASE64` (or ad-hoc `codesign --force --sign -`), packages `YouTubeRust-${RELEASE_TAG}-ios-arm64.ipa`, and validates with `unzip -t`.
7. **`publish-release` (`ubuntu-latest`)**
   - Downloads all artifacts into `release-assets/`.
   - Generates `SHA256SUMS.txt` via `sha256sum * > SHA256SUMS.txt`.
   - Generates GitHub SLSA Build Provenance attestations via `actions/attest-build-provenance@v2` (`subject-path: "release-assets/*"`).
   - Publishes the GitHub Release via `softprops/action-gh-release@v2` with all assets and `SHA256SUMS.txt`.

---

## 3. Artifact Naming & Integrity Contract (Required by In-App Auto-Updater)

Already-released versions of YouTubeRust discover and verify updates strictly by asset filename and checksum format. Any future workflow change must preserve this contract:

| `UpdateTarget` (OS / Arch) | GitHub Release Asset Filename | Packaged Payload / Target | Notes |
| :--- | :--- | :--- | :--- |
| Windows `x86_64` | `YouTubeRust-${TAG}-windows-x86_64.zip` | `YouTubeRust.exe`, `libmpv-2.dll`, `LICENSE.txt` | Zip archive extracted in-place for atomic swap helper |
| Linux `x86_64` (tarball) | `YouTubeRust-${TAG}-linux-x86_64.tar.gz` | `youtuberust`, `youtuberust.desktop`, `youtuberust.png`, `LICENSE` | Used for writable user-space in-place upgrades |
| Linux `x86_64` (Debian/Ubuntu) | `YouTubeRust-${TAG}-linux-x86_64.deb` | `/usr/bin/youtuberust` + desktop entry & icon | Offered alongside tarball when system-installed |
| macOS `arm64` | `YouTubeRust-${TAG}-macos-arm64.dmg` | `YouTubeRust.app` | Verified DMG opened in Finder |
| macOS `x86_64` | `YouTubeRust-${TAG}-macos-x86_64.dmg` | `YouTubeRust.app` | Verified DMG opened in Finder |
| Android `arm64-v8a` | `YouTubeRust-${TAG}-android-arm64.apk` | `dev.youtuberust.app` (`arm64-v8a`) | Must be signed with the matching release keystore |
| iOS `arm64` | `YouTubeRust-${TAG}-ios-arm64.ipa` | `Payload/YouTubeRust.app` | Installed externally via sideloading / Xcode |
| All platforms (manifest) | `SHA256SUMS.txt` | GNU `sha256sum` lines | Mandatory integrity manifest for all assets |

### `SHA256SUMS.txt` Format

Generated by `sha256sum * > SHA256SUMS.txt` (GNU coreutils format with two spaces separating digest and filename):

```text
<64-lowercase-hex-sha256>  YouTubeRust-v0.1.7-windows-x86_64.zip
<64-lowercase-hex-sha256>  YouTubeRust-v0.1.7-android-arm64.apk
```

- `TAG` always includes the leading `v` (for example `v0.1.7`).
- Both the `YouTubeRust-${TAG}-...` filename and the exact `SHA256SUMS.txt` filename are required for automated verification to succeed.

---

## 4. In-App Auto-Update Flow & Platform Install Behavior

### Discovery, Scheduling & Verification

1. **Release Check Endpoint:** Queries `https://api.github.com/repos/PhamTriHien/YouTubeRust/releases/latest`.
2. **Schedule & Triggers:**
   - Runs automatically ~3 seconds after startup and every 6 hours while running when `Settings.auto_check_updates` is enabled.
   - Can be invoked manually at any time from **Settings -> Updates**.
3. **Version Evaluation & Skip State:**
   - Compares the latest release tag (`vX.Y.Z`) using SemVer against the running application version.
   - Choosing **Skip** persists the version in `Settings.skipped_update_version` so automatic prompts ignore that specific release (manual checks in **Settings -> Updates** remain available).
4. **Download & Mandatory Integrity Check:**
   - Streams the matching release asset and `SHA256SUMS.txt` into `<data_dir>/updates/`:
     - Windows: `%APPDATA%\YouTubeRust\updates\`
     - Linux: `$XDG_DATA_HOME/YouTubeRust/updates/` (or `~/.local/share/YouTubeRust/updates/`)
     - macOS: `~/Library/Application Support/YouTubeRust/updates/`
     - Android: `<app filesDir>/YouTubeRust/updates/`
   - Computes the SHA-256 digest of the downloaded asset and requires an exact match against its entry in `SHA256SUMS.txt` before extracting, launching, or installing anything. Failed or mismatched downloads are rejected.

### Per-Platform Apply Behavior

- **Windows (`x86_64`):**
  - Extracts `YouTubeRust.exe` (and `libmpv-2.dll` when present) from `YouTubeRust-${TAG}-windows-x86_64.zip`.
  - Spawns a detached swap helper script that waits for the active process to exit, backs up existing binaries to `.old` for rollback on failure, moves the staged `YouTubeRust.exe` and `libmpv-2.dll` into place, and relaunches the app automatically.
- **Android (`arm64-v8a`):**
  - Verifies `YouTubeRust-${TAG}-android-arm64.apk` SHA-256 against `SHA256SUMS.txt`.
  - Checks `REQUEST_INSTALL_PACKAGES` via `canRequestPackageInstalls()`. If permission is not granted yet, directs the user to Android's **Install unknown apps** settings screen for `YouTubeRust`.
  - Launches the system package installer using a `content://` URI provided by `FileProvider` (`dev.youtuberust.app.fileprovider`).
  - Note: Android requires the downloaded APK to carry the same release signing key as the installed app.
- **Linux (`x86_64`):**
  - Extracts `youtuberust` from `YouTubeRust-${TAG}-linux-x86_64.tar.gz` and replaces the running binary in-place when the install path is user-writable.
  - When installed system-wide (for example `/usr/bin/youtuberust` from the `.deb` package) without user write permission, surfaces the verified `.tar.gz`/`.deb` path so the user can upgrade with `sudo apt install` or privileged copy.
- **macOS (`arm64` / `x86_64`) & iOS (`arm64`):**
  - **macOS:** Verifies `YouTubeRust-${TAG}-macos-<arch>.dmg` and opens it in Finder so the user can drag `YouTubeRust.app` into `/Applications` (run `xattr -cr /Applications/YouTubeRust.app` once if the release uses ad-hoc signing).
  - **iOS:** Opens the GitHub Release page for manual `.ipa` sideloading (AltStore, SideStore, Sideloadly, TrollStore, or Xcode signing).

---

## 5. Local Verification, Build & Deploy Procedure

### 5.1 Pre-Build Verification Gates

Run the workspace gates (matching `.github/workflows/ci.yml`) before building or tagging:

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

When modifying mobile/Android/iOS paths, also run the mobile Clippy checks (with NDK / iOS SDK env vars set):

```bash
# Android ARM64
cargo clippy --lib --target aarch64-linux-android --no-default-features --features mobile -p yt-app -- -D warnings

# iOS ARM64 (macOS with Xcode)
cargo clippy --bin yt-app --target aarch64-apple-ios --no-default-features --features mobile -p yt-app -- -D warnings
```

### 5.2 Desktop Release Binary Build

```bash
cargo build --release --bin yt-desktop -p yt-desktop
```

- Windows output: `target\release\yt-desktop.exe` (deployed/staged as `YouTubeRust.exe` alongside `libmpv-2.dll`).
- Linux / macOS output: `target/release/yt-desktop`.

On Debian/Ubuntu, ensure system build & runtime dependencies are installed first:

```bash
sudo apt-get install -y libgl1-mesa-dev libx11-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libwayland-dev libssl-dev pkg-config libmpv2
```

### 5.3 Android ARM64 Cross-Compile & Signed APK

1. Install the Rust target once:
   ```bash
   rustup target add aarch64-linux-android
   ```
2. Export Android NDK LLVM toolchain environment variables (adjust `<NDK_HOME>` and host prebuilt tag — `linux-x86_64`, `darwin-x86_64`, or `windows-x86_64` — and use `.cmd` / `.exe` suffixes on Windows):
   ```bash
   TOOLCHAIN="<NDK_HOME>/toolchains/llvm/prebuilt/<host-tag>/bin"
   export CC_aarch64_linux_android="$TOOLCHAIN/aarch64-linux-android26-clang"
   export CXX_aarch64_linux_android="$TOOLCHAIN/aarch64-linux-android26-clang++"
   export AR_aarch64_linux_android="$TOOLCHAIN/llvm-ar"
   export CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER="$TOOLCHAIN/aarch64-linux-android26-clang"
   ```
   On PowerShell (Windows):
   ```powershell
   $toolchain = "<NDK_HOME>\toolchains\llvm\prebuilt\windows-x86_64\bin"
   $env:CC_aarch64_linux_android = "$toolchain\aarch64-linux-android26-clang.cmd"
   $env:CXX_aarch64_linux_android = "$toolchain\aarch64-linux-android26-clang++.cmd"
   $env:AR_aarch64_linux_android = "$toolchain\llvm-ar.exe"
   $env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = "$toolchain\aarch64-linux-android26-clang.cmd"
   ```
3. Build `libyt_app.so` and copy it into Gradle's `jniLibs` directory:
   ```bash
   cargo build --release --lib --target aarch64-linux-android --no-default-features --features mobile -p yt-app
   mkdir -p android/app/src/main/jniLibs/arm64-v8a
   cp target/aarch64-linux-android/release/libyt_app.so android/app/src/main/jniLibs/arm64-v8a/libyt_app.so
   ```
4. Configure release keystore environment variables (keep keystores and passwords out of git) and build + verify the APK:
   ```bash
   export ANDROID_KEYSTORE_PATH="<path-to-release.jks>"
   export ANDROID_KEYSTORE_PASSWORD="<keystore-password>"
   export ANDROID_KEY_ALIAS="<key-alias>"
   export ANDROID_KEY_PASSWORD="<key-password>"

   gradle -p android assembleRelease --no-daemon
   "<ANDROID_HOME>/build-tools/<version>/apksigner" verify --verbose android/app/build/outputs/apk/release/app-release.apk
   ```
5. Deploy to a connected Android device via ADB:
   ```bash
   adb install -r android/app/build/outputs/apk/release/app-release.apk
   ```

### 5.4 Local Target Deployment & SHA-256 Verification

When deploying locally built binaries to an existing desktop location or connected device, overwrite the existing deployment in-place under its established filename rather than keeping stale copies:

- **Windows (PowerShell):**
  ```powershell
  Stop-Process -Name "YouTubeRust" -ErrorAction SilentlyContinue
  Copy-Item -Force "target\release\yt-desktop.exe" "<DEPLOY_DIR>\YouTubeRust.exe"
  Copy-Item -Force "<MPV_DEV_DIR>\libmpv-2.dll" "<DEPLOY_DIR>\libmpv-2.dll"
  Get-FileHash "target\release\yt-desktop.exe", "<DEPLOY_DIR>\YouTubeRust.exe" -Algorithm SHA256
  ```
- **Linux / macOS:**
  ```bash
  install -m 0755 target/release/yt-desktop "<DEPLOY_DIR>/youtuberust"
  sha256sum target/release/yt-desktop "<DEPLOY_DIR>/youtuberust"
  ```
- **Android (ADB):**
  Confirm `libyt_app.so` matches `target/aarch64-linux-android/release/libyt_app.so` and verify the installed package version matches `android/app/build.gradle.kts`:
  ```bash
  sha256sum target/aarch64-linux-android/release/libyt_app.so android/app/src/main/jniLibs/arm64-v8a/libyt_app.so
  adb shell dumpsys package dev.youtuberust.app | grep -E "versionCode|versionName"
  ```

### 5.5 Commit, Push & Tag Release

1. Verify `git status` and `git diff` contain only intended changes (never commit `.jks` files, passwords, `local.properties`, or temporary artifacts).
2. Commit and push `main`:
   ```bash
   git add -A
   git commit -m "chore: release vX.Y.Z"
   git push origin main
   ```
3. Create and push the release tag to trigger `.github/workflows/release.yml`:
   ```bash
   git tag vX.Y.Z
   git push origin vX.Y.Z
   ```

---

## 6. CI Signing Secrets & Rollback

### GitHub Actions Repository Secrets

| Platform | Secret Names | Requirement & Fallback Behavior |
| :--- | :--- | :--- |
| **Android** | `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD` | **Required** (`build-android` fails if `ANDROID_KEYSTORE_BASE64` is missing). Enables v1/v2/v3 APK signing. |
| **Windows** | `WINDOWS_CERT_PFX_BASE64`, `WINDOWS_CERT_PASSWORD` | **Optional.** Signs `YouTubeRust.exe` via `signtool.exe` when both are set; otherwise leaves binary unsigned. |
| **macOS** | `MACOS_CERT_P12_BASE64`, `MACOS_CERT_PASSWORD`, `MACOS_SIGN_IDENTITY` | **Optional.** Signs `YouTubeRust.app` with Developer ID when set; otherwise ad-hoc signs (`codesign --force --deep --sign -`). |
| **macOS Notarization** | `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID` | **Optional.** Submits and staples the `.dmg` via `xcrun notarytool` when `MACOS_CERT_P12_BASE64` and all three Apple secrets are set. |
| **iOS** | `IOS_CERT_P12_BASE64`, `IOS_CERT_PASSWORD`, `IOS_SIGN_IDENTITY`, `IOS_PROVISIONING_PROFILE_BASE64` | **Optional.** Signs `.app` with embedded provisioning profile when cert + identity + profile are set; otherwise ad-hoc signs (`codesign --force --sign -`). |

### Rollback Procedure

1. **Roll Forward (Preferred for published releases):**
   - Once `vX.Y.Z` is live on GitHub Releases, clients may have already cached the version, recorded `skipped_update_version`, or verified `SHA256SUMS.txt` / SLSA attestations.
   - Do **not** rewrite a published tag after rollout. Fix the regression on `main`, complete the **Version Bump Checklist** for `vX.Y.(Z+1)` (including a strictly higher Android `versionCode`), push `main`, and push the new tag.
2. **Remove & Re-tag (Only when a workflow failed or an unpublished/broken release was caught before user rollout):**
   - Delete the broken GitHub Release (`gh release delete vX.Y.Z --yes` or via the GitHub Releases UI).
   - Delete the remote and local tags:
     ```bash
     git push --delete origin vX.Y.Z
     git tag -d vX.Y.Z
     ```
   - Fix the issue on `main`, push `main`, and recreate/push `vX.Y.Z` (or trigger `.github/workflows/release.yml` via `workflow_dispatch` with the corrected commit).
