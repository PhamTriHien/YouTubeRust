# YouTubeRust

Cross-platform YouTube client written in Rust with a pure native `egui` + `libmpv` Desktop UI (`apps/yt-desktop`), Dioxus Mobile UI (`apps/yt-app`), local SQLite storage, multi-account login and channel switching, LAN device synchronization, multi-region search, native Android playback integration, and automatic in-app updates.

## Supported Platforms

- **Windows** (`x86_64`) — `.zip` archive with native `YouTubeRust.exe` + `libmpv-2.dll` (zero WebView2 dependency)
- **Linux** (`x86_64`) — `.tar.gz` archive and `.deb` package (native OpenGL + `libmpv2`, zero WebKit2GTK dependency)
- **macOS** (`arm64` & `x86_64`) — `.dmg` disk image with `.app` bundle (bundled `libmpv.2.dylib`)
- **Android** (`arm64-v8a`) — signed release `.apk` with Picture-in-Picture and MediaSession controls
- **iOS** (`arm64`) — `.ipa` package (`Payload/YouTubeRust.app`) for iPhone/iPad (iOS 15.0+) with WKWebView Picture-in-Picture and background audio

## Downloads & Integrity Verification

Prebuilt binaries for each tagged release are published on the [GitHub Releases](../../releases) page alongside:

- `SHA256SUMS.txt` for verifying downloaded archives and APKs
- GitHub SLSA Build Provenance attestations (`gh attestation verify <file> -R PhamTriHien/YouTubeRust`)

### In-App Updates

Desktop and Android builds automatically check GitHub Releases for newer versions, verify the downloaded asset against `SHA256SUMS.txt`, and apply an in-place upgrade (Windows and writable Linux installs) or hand off to the system installer or release page (Android, macOS, and iOS). Update checks can also be triggered or configured in **Settings -> Updates**. See the [Deploy & Auto-Update Guide](docs/DEPLOY_AND_UPDATE.md) for the release pipeline, artifact contract, and local build/deploy steps.

### Windows

1. Download `YouTubeRust-<version>-windows-x86_64.zip` from Releases and verify its SHA-256 hash against `SHA256SUMS.txt`.
2. Extract the archive (keep `YouTubeRust.exe` and `libmpv-2.dll` in the same folder) and run `YouTubeRust.exe`.

### Linux

- **Debian / Ubuntu:**
  ```bash
  sudo apt install ./YouTubeRust-<version>-linux-x86_64.deb
  ```
- **Tarball:** Extract `YouTubeRust-<version>-linux-x86_64.tar.gz` and run `./youtuberust`. Requires `libmpv2`, `libgl1`, and `libxkbcommon0`.

### macOS

1. Download `YouTubeRust-<version>-macos-arm64.dmg` (Apple Silicon) or `YouTubeRust-<version>-macos-x86_64.dmg` (Intel).
2. Open the DMG and drag `YouTubeRust.app` to `Applications`.
3. If the release build uses ad-hoc signing instead of a notarized Developer ID certificate, clear the quarantine attribute once before opening:
   ```bash
   xattr -cr /Applications/YouTubeRust.app
   ```

### Android

1. Download `YouTubeRust-<version>-android-arm64.apk`.
2. Verify the APK signature and SHA-256 checksum, then install on an ARM64 Android device (Android 8.0 / API 26 or newer).

### iOS

1. Download `YouTubeRust-<version>-ios-arm64.ipa` and verify its SHA-256 checksum against `SHA256SUMS.txt`.
2. Unless built with Apple Developer signing secrets, the `.ipa` is ad-hoc signed: install onto an iPhone or iPad (iOS 15.0+) using AltStore, SideStore, Sideloadly, TrollStore, or Xcode signing with your own provisioning profile.

## Building from Source

### Desktop (Windows / Linux / macOS)

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin yt-desktop -p yt-desktop
```

On Ubuntu/Debian, install build & runtime dependencies first:

```bash
sudo apt-get install -y libgl1-mesa-dev libx11-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libwayland-dev libssl-dev pkg-config libmpv2
```

### Android (ARM64)

1. Add the Android Rust target and configure the NDK linker/compiler (`aarch64-linux-android26-clang` and `llvm-ar`):
   ```bash
   rustup target add aarch64-linux-android
   cargo build --release --lib --target aarch64-linux-android --no-default-features --features mobile -p yt-app
   ```
2. Copy the compiled library into the Gradle JNI directory and build the APK:
   ```bash
   mkdir -p android/app/src/main/jniLibs/arm64-v8a
   cp target/aarch64-linux-android/release/libyt_app.so android/app/src/main/jniLibs/arm64-v8a/
   gradle -p android assembleRelease --no-daemon
   ```

### iOS (ARM64, on macOS with Xcode)

```bash
rustup target add aarch64-apple-ios
SDKROOT="$(xcrun --sdk iphoneos --show-sdk-path)" \
IPHONEOS_DEPLOYMENT_TARGET=15.0 \
cargo build --release --bin yt-app --target aarch64-apple-ios --no-default-features --features mobile -p yt-app
```

## Optional CI Signing Secrets

- **Android (configured for official release APKs):** `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`
- **Windows Authenticode (optional):** `WINDOWS_CERT_PFX_BASE64`, `WINDOWS_CERT_PASSWORD`
- **macOS Developer ID (optional):** `MACOS_CERT_P12_BASE64`, `MACOS_CERT_PASSWORD`, `MACOS_SIGN_IDENTITY`, plus optional `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID` for notarization
- **iOS Developer Distribution (optional):** `IOS_CERT_P12_BASE64`, `IOS_CERT_PASSWORD`, `IOS_SIGN_IDENTITY`, `IOS_PROVISIONING_PROFILE_BASE64`
