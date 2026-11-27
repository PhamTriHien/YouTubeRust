use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let Ok(out_dir) = env::var("OUT_DIR").map(PathBuf::from) else {
        return;
    };
    let ico_path = out_dir.join("app.ico");
    let manifest_path = out_dir.join("app.manifest");
    let rc_path = out_dir.join("app.rc");
    let res_path = out_dir.join("app.res");

    if let Err(e) = write_multi_ico(&ico_path) {
        println!("cargo:warning=failed to write Windows .ico: {e}");
        return;
    }
    let major = env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "0".into());
    let minor = env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "1".into());
    let patch = env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".into());
    let pkg_version = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.1.0".into());
    let win_ver_comma = format!("{major},{minor},{patch},0");
    let win_ver_dot = format!("{major}.{minor}.{patch}.0");

    let manifest_xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="{win_ver_dot}" processorArchitecture="*" name="PhamTriHien.YouTubeRust" type="win32"/>
  <description>YouTubeRust Desktop Client</description>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false"/>
      </requestedPrivileges>
    </security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application>
      <supportedOS Id="{{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}}"/>
      <supportedOS Id="{{1f676c76-80e1-4239-95bb-83d0f6d0da78}}"/>
      <supportedOS Id="{{4a2f28e3-53b9-4441-ba9c-d69d4a4a6e38}}"/>
      <supportedOS Id="{{35138b9a-5d96-4fbd-8e2d-a2440225f93a}}"/>
    </application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
</assembly>
"#
    );
    if let Err(e) = fs::write(&manifest_path, manifest_xml) {
        println!("cargo:warning=failed to write app.manifest: {e}");
        return;
    }

    let is_msvc = env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    let mut rc_content = format!(
        r#"1 ICON "{ico}"
1 VERSIONINFO
FILEVERSION {win_ver_comma}
PRODUCTVERSION {win_ver_comma}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "PhamTriHien\0"
            VALUE "FileDescription", "YouTubeRust Desktop Client\0"
            VALUE "FileVersion", "{win_ver_dot}\0"
            VALUE "InternalName", "YouTubeRust\0"
            VALUE "LegalCopyright", "Copyright (c) 2026 PhamTriHien (MIT License)\0"
            VALUE "OriginalFilename", "YouTubeRust.exe\0"
            VALUE "ProductName", "YouTubeRust\0"
            VALUE "ProductVersion", "{pkg_version}\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#,
        ico = ico_path.display().to_string().replace('\\', "\\\\"),
    );
    if !is_msvc {
        rc_content.push_str(&format!(
            "1 24 \"{}\"\r\n",
            manifest_path.display().to_string().replace('\\', "\\\\")
        ));
    }
    if let Err(e) = fs::write(&rc_path, rc_content) {
        println!("cargo:warning=failed to write app.rc: {e}");
        return;
    }

    let Some(rc_exe) = find_rc_exe() else {
        println!("cargo:warning=rc.exe not found; skipping embedded Windows resource");
        return;
    };
    let status = Command::new(&rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_path)
        .arg(&rc_path)
        .status();
    match status {
        Ok(s) if s.success() && res_path.is_file() => {
            println!("cargo:rustc-link-arg-bins={}", res_path.display());
            if is_msvc {
                println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
                println!(
                    "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
                    manifest_path.display()
                );
            }
        }
        Ok(s) => {
            println!("cargo:warning=rc.exe exited with {s}; skipping embedded resource");
        }
        Err(e) => {
            println!("cargo:warning=failed to execute rc.exe: {e}");
        }
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let arch_dir = match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("aarch64") => "arm64",
        Ok("x86") => "x86",
        _ => "x64",
    };
    let kits_bin = Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin");
    let Ok(entries) = fs::read_dir(kits_bin) else {
        return None;
    };
    let mut versions: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.is_dir())
        .collect();
    versions.sort();
    versions.reverse();
    for ver in versions {
        let cand = ver.join(arch_dir).join("rc.exe");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn render_icon_bgra(size: usize) -> Vec<u8> {
    let mut bgra = vec![0u8; size * size * 4];
    let s = size as f32;
    let margin_x = s * 0.0625;
    let margin_y = s * 0.1875;
    let radius = s * 0.15625;
    let cx = s * 0.5;
    let cy = s * 0.5;

    for y in 0..size {
        for x in 0..size {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            let left = margin_x;
            let right = s - margin_x;
            let top = margin_y;
            let bottom = s - margin_y;
            if fx < left || fx > right || fy < top || fy > bottom {
                continue;
            }
            let inner_l = left + radius;
            let inner_r = right - radius;
            let inner_t = top + radius;
            let inner_b = bottom - radius;
            let dx = if fx < inner_l {
                inner_l - fx
            } else if fx > inner_r {
                fx - inner_r
            } else {
                0.0
            };
            let dy = if fy < inner_t {
                inner_t - fy
            } else if fy > inner_b {
                fy - inner_b
            } else {
                0.0
            };
            if dx * dx + dy * dy > radius * radius {
                continue;
            }
            let tri_l = cx - s * 0.10;
            let tri_r = cx + s * 0.16;
            let in_tri = fx >= tri_l
                && fx <= tri_r
                && (fy - cy).abs() <= (tri_r - fx) * 0.57;

            // Windows DIB stores bottom-up rows in BGRA order
            let dib_row = size - 1 - y;
            let idx = (dib_row * size + x) * 4;
            if in_tri {
                bgra[idx] = 255;
                bgra[idx + 1] = 255;
                bgra[idx + 2] = 255;
                bgra[idx + 3] = 255;
            } else {
                bgra[idx] = 35;
                bgra[idx + 1] = 24;
                bgra[idx + 2] = 230;
                bgra[idx + 3] = 255;
            }
        }
    }
    bgra
}

fn build_dib_entry(size: usize) -> Vec<u8> {
    let pixel_bytes = render_icon_bgra(size);
    let mask_stride = size.div_ceil(32) * 4;
    let mask_bytes = vec![0u8; mask_stride * size];
    let mut out = Vec::with_capacity(40 + pixel_bytes.len() + mask_bytes.len());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(size as i32).to_le_bytes());
    out.extend_from_slice(&((size * 2) as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    out.extend_from_slice(&pixel_bytes);
    out.extend_from_slice(&mask_bytes);
    out
}

fn write_multi_ico(path: &Path) -> std::io::Result<()> {
    let sizes = [16usize, 32usize, 48usize, 64usize, 128usize];
    let entries: Vec<Vec<u8>> = sizes.iter().map(|&sz| build_dib_entry(sz)).collect();
    let count = sizes.len() as u16;
    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6 + (sizes.len() * 16) as u32;
    for (&sz, data) in sizes.iter().zip(entries.iter()) {
        ico.push(if sz >= 256 { 0 } else { sz as u8 });
        ico.push(if sz >= 256 { 0 } else { sz as u8 });
        ico.push(0);
        ico.push(0);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(data.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for data in entries {
        ico.extend_from_slice(&data);
    }
    fs::write(path, ico)
}
