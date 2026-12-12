use std::{env, fs, path::PathBuf};

fn main() {
    slint_build::compile("ui/app.slint").expect("failed to compile Slint UI");
    ensure_linux_skia_runtime_links();
}

/// 当 Linux 系统已安装运行时共享库（如 `libfreetype.so.6` / `libfontconfig.so.1`）
/// 但尚未安装 `-devel` 包的无版本 `.so` 软链时，在 `OUT_DIR` 内自动补充链接用软链，
/// 使预编译 Skia 静态库无需额外安装系统开发包即可完成链接。
#[cfg(target_os = "linux")]
fn ensure_linux_skia_runtime_links() {
    use std::os::unix::fs::symlink;

    let Ok(out_dir) = env::var("OUT_DIR") else {
        return;
    };
    let shim_dir = PathBuf::from(out_dir).join("link-shims");
    let lib_dirs = [
        "/usr/lib64",
        "/usr/lib/x86_64-linux-gnu",
        "/usr/lib/aarch64-linux-gnu",
        "/usr/lib",
    ];
    let targets = [
        ("libfreetype.so", "libfreetype.so.6"),
        ("libfontconfig.so", "libfontconfig.so.1"),
    ];

    let mut need_shim_dir = false;
    for (unversioned, versioned) in targets {
        // 如果系统目录本身已有无版本 .so（已安装 -devel 包），无需 shim
        if lib_dirs
            .iter()
            .any(|dir| PathBuf::from(dir).join(unversioned).exists())
        {
            continue;
        }

        let Some(runtime_path) = lib_dirs
            .iter()
            .map(|dir| PathBuf::from(dir).join(versioned))
            .find(|p| p.exists())
        else {
            continue;
        };

        if fs::create_dir_all(&shim_dir).is_ok() {
            let link_path = shim_dir.join(unversioned);
            let _ = fs::remove_file(&link_path);
            if symlink(&runtime_path, &link_path).is_ok() {
                need_shim_dir = true;
            }
        }
    }

    if need_shim_dir {
        println!("cargo:rustc-link-search=native={}", shim_dir.display());
    }
}

#[cfg(not(target_os = "linux"))]
fn ensure_linux_skia_runtime_links() {}
