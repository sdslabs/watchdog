use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn bpftool_works(candidate: &Path) -> bool {
    Command::new(candidate)
        .arg("version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn find_bpftool() -> Option<PathBuf> {
    if let Ok(path) = env::var("BPFTOOL") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Some(p);
        }
    }
    if bpftool_works(Path::new("bpftool")) {
        return Some(PathBuf::from("bpftool"));
    }
    for path in [
        "/usr/sbin/bpftool",
        "/sbin/bpftool",
        "/usr/bin/bpftool",
        "/usr/local/sbin/bpftool",
        "/usr/local/bin/bpftool",
    ] {
        let candidate = Path::new(path);
        if candidate.is_file() && bpftool_works(candidate) {
            return Some(candidate.to_path_buf());
        }
    }
    if let Ok(entries) = fs::read_dir("/usr/lib/linux-tools") {
        for entry in entries.flatten() {
            let candidate = entry.path().join("bpftool");
            if candidate.is_file() && bpftool_works(&candidate) {
                return Some(candidate);
            }
        }
    }
    None
}

fn target_bpf_arch() -> &'static str {
    match env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "x86",
        Ok("aarch64") => "arm64",
        Ok("arm") => "arm",
        Ok("riscv64") => "riscv",
        Ok("powerpc64") => "powerpc",
        _ => "x86",
    }
}

fn main() {
    let bpf_src = Path::new("bpf/watchdog_ebpf.bpf.c");
    let repo_vmlinux = Path::new("bpf/vmlinux.h");
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let bpf_obj = out_dir.join("watchdog_ebpf.bpf.o");

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed={}", bpf_src.display());
    println!("cargo:rerun-if-changed={}", repo_vmlinux.display());

    let vmlinux_dir = if repo_vmlinux.exists() {
        PathBuf::from("bpf")
    } else {
        let generated = out_dir.join("vmlinux.h");
        let btf = Path::new("/sys/kernel/btf/vmlinux");
        if !btf.exists() {
            panic!("missing bpf/vmlinux.h and /sys/kernel/btf/vmlinux");
        }
        let bpftool = find_bpftool().expect("bpftool not found (install bpftool or linux-tools)");
        let out = Command::new(bpftool)
            .args(["btf", "dump", "file"])
            .arg(btf)
            .args(["format", "c"])
            .output()
            .expect("failed to run bpftool");
        if !out.status.success() {
            panic!("bpftool failed: {}", String::from_utf8_lossy(&out.stderr));
        }
        fs::write(&generated, &out.stdout).expect("failed to write vmlinux.h");
        out_dir.clone()
    };

    let arch_define = format!("-D__TARGET_ARCH_{}", target_bpf_arch());
    let status = Command::new("clang")
        .args(["-O2", "-g", "-target", "bpf", &arch_define])
        .arg("-Ibpf")
        .arg(format!("-I{}", vmlinux_dir.display()))
        .arg("-c")
        .arg(bpf_src)
        .arg("-o")
        .arg(&bpf_obj)
        .status()
        .expect("failed to run clang");
    if !status.success() {
        panic!("clang failed compiling {}", bpf_src.display());
    }

    let strip_status = Command::new("llvm-strip")
        .arg("-g")
        .arg(&bpf_obj)
        .status()
        .expect("failed to run llvm-strip");
    if !strip_status.success() {
        panic!("llvm-strip failed on {}", bpf_obj.display());
    }
}
