# YouTubeRust

Cross-platform YouTube client written in Rust with Dioxus desktop/mobile UI, local SQLite storage, LAN device synchronization, multi-region search, and native Android playback integration.

## Supported Platforms

- **Windows** (`x86_64`) — `.zip` archive with native `YouTubeRust.exe`
- **Linux** (`x86_64`) — `.tar.gz` archive and `.deb` package (WebKit2GTK 4.1)
- **macOS** (`arm64` & `x86_64`) — `.dmg` disk image with `.app` bundle
- **Android** (`arm64-v8a`) — signed release `.apk` with Picture-in-Picture and MediaSession controls

## Downloads & Integrity Verification

Prebuilt binaries for each tagged release are published on the [GitHub Releases](../../releases) page alongside:

- `SHA256SUMS.txt` for verifying downloaded archives and APKs
- GitHub SLSA Build Provenance attestations (`gh attestation verify <file> -R PhamTriHien/YouTubeRust`)

### Windows

1. Download `YouTubeRust-<version>-windows-x86_64.zip` from Releases and verify its SHA-256 hash against `SHA256SUMS.txt`.
2. Extract the archive and run `YouTubeRust.exe`.

### Linux

- **Debian / Ubuntu:**
  ```bash
  sudo apt install ./YouTubeRust-<version>-linux-x86_64.deb
  ```
- **Tarball:** Extract `YouTubeRust-<version>-linux-x86_64.tar.gz` and run `./youtuberust`. Requires `libwebkit2gtk-4.1-0`, `libgtk-3-0`, and `libayatana-appindicator3-1`.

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

## Building from Source

### Desktop (Windows / Linux / macOS)

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --bin yt-app -p yt-app
```

On Ubuntu/Debian, install build dependencies first:

```bash
sudo apt-get install -y libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev libxdo-dev libsoup-3.0-dev libjavascriptcoregtk-4.1-dev libssl-dev pkg-config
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

## Optional CI Signing Secrets

- **Android (configured for official release APKs):** `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS`, `ANDROID_KEY_PASSWORD`
- **Windows Authenticode (optional):** `WINDOWS_CERT_PFX_BASE64`, `WINDOWS_CERT_PASSWORD`
- **macOS Developer ID (optional):** `MACOS_CERT_P12_BASE64`, `MACOS_CERT_PASSWORD`, `MACOS_SIGN_IDENTITY`, plus optional `APPLE_ID`, `APPLE_APP_PASSWORD`, `APPLE_TEAM_ID` for notarization
