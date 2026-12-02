//! `chispa microvm build-image` (vault/CONTRACT.md §13): the guest rootfs,
//! an ext4 image built without privileges. It holds the running `chispa`
//! executable as `/sbin/init`, the shared libraries `ldd` lists for it at
//! their paths (the loader also at the path the executable asks for), and
//! the empty `/dev`, `/proc`, `/sys` and `/tmp` where the guest mounts its
//! filesystems; without `/dev` the kernel does not mount devtmpfs.
//!
//! The files are staged in `<out>/rootfs.staging/`, then
//! `truncate -s <size> <out>/rootfs.ext4` and
//! `mkfs.ext4 -q -d <staging> -E root_owner=0:0 -F <out>/rootfs.ext4`, with
//! a size of the staged files plus 64 MiB; the staging directory is removed
//! afterwards.

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;

/// Free room in the image besides its files: ext4 metadata and journal.
const SLACK_BYTES: u64 = 64 << 20;
/// Mount points of the guest.
const EMPTY_DIRS: &[&str] = &["dev", "proc", "sys", "tmp"];

/// Builds `<out>/rootfs.ext4` and returns its path.
pub fn build_image(out: &Path) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("current executable: {e}"))?;
    let ldd = Command::new("ldd")
        .arg(&exe)
        .output()
        .map_err(|e| format!("ldd: {e}"))?;
    if !ldd.status.success() {
        return Err(format!(
            "ldd {}: {}",
            exe.display(),
            String::from_utf8_lossy(&ldd.stderr).trim()
        ));
    }
    let files = image_files(&exe, &String::from_utf8_lossy(&ldd.stdout));

    std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    let staging = out.join("rootfs.staging");
    let built = stage(&staging, &files).and_then(|size| {
        let image = out.join("rootfs.ext4");
        let _ = std::fs::remove_file(&image);
        run(Command::new("truncate")
            .arg("-s")
            .arg((size + SLACK_BYTES).to_string())
            .arg(&image))?;
        run(Command::new("mkfs.ext4")
            .arg("-q")
            .arg("-d")
            .arg(&staging)
            .args(["-E", "root_owner=0:0", "-F"])
            .arg(&image))?;
        Ok(image)
    });
    let _ = std::fs::remove_dir_all(&staging);
    built
}

/// `(source, path in the image)` of every file of the image: the executable
/// as `/sbin/init`, then each library of the `ldd` output at the path it
/// resolved to, and the loader also at the path on the left of its `=>`,
/// which is the one the executable names.
fn image_files(exe: &Path, ldd: &str) -> Vec<(PathBuf, PathBuf)> {
    let mut files = vec![(exe.to_path_buf(), PathBuf::from("/sbin/init"))];
    let mut add = |source: &str, target: &str| {
        let entry = (PathBuf::from(source), PathBuf::from(target));
        if !files.iter().any(|(_, t)| *t == entry.1) {
            files.push(entry);
        }
    };
    for line in ldd.lines() {
        // `name => /path (0x...)`, `/path (0x...)` or `linux-vdso.so.1 (0x...)`.
        let (name, resolved) = match line.split_once("=>") {
            Some((name, rest)) => (name.trim(), rest.split_whitespace().next()),
            None => (line.trim(), line.split_whitespace().next()),
        };
        let Some(resolved) = resolved.filter(|path| path.starts_with('/')) else {
            continue;
        };
        add(resolved, resolved);
        if name.starts_with('/') {
            add(resolved, name);
        }
    }
    files
}

/// Copies `files` and creates the empty directories under `staging`, and
/// returns the bytes copied.
fn stage(staging: &Path, files: &[(PathBuf, PathBuf)]) -> Result<u64, String> {
    let _ = std::fs::remove_dir_all(staging);
    for dir in EMPTY_DIRS {
        let dir = staging.join(dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let mut size = 0;
    for (source, target) in files {
        let target = staging.join(target.strip_prefix("/").unwrap_or(target));
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        size += std::fs::copy(source, &target)
            .map_err(|e| format!("copy {} to {}: {e}", source.display(), target.display()))?;
    }
    Ok(size)
}

fn run(command: &mut Command) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command.output().map_err(|e| format!("{program}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "{program} failed with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_the_executable_and_its_libraries() {
        let ldd = "\tlinux-vdso.so.1 (0x00007fc8ed624000)\n\
                   \tlibgcc_s.so.1 => /usr/lib/libgcc_s.so.1 (0x00007fc8ed5cf000)\n\
                   \tlibm.so.6 => /usr/lib/libm.so.6 (0x00007fc8ed498000)\n\
                   \tlibc.so.6 => /usr/lib/libc.so.6 (0x00007fc8e8c00000)\n\
                   \t/lib64/ld-linux-x86-64.so.2 => /usr/lib64/ld-linux-x86-64.so.2 (0x00007fc8ed626000)\n";
        let files = image_files(Path::new("/build/chispa"), ldd);
        let pairs: Vec<(&str, &str)> = files
            .iter()
            .map(|(s, t)| (s.to_str().unwrap(), t.to_str().unwrap()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("/build/chispa", "/sbin/init"),
                ("/usr/lib/libgcc_s.so.1", "/usr/lib/libgcc_s.so.1"),
                ("/usr/lib/libm.so.6", "/usr/lib/libm.so.6"),
                ("/usr/lib/libc.so.6", "/usr/lib/libc.so.6"),
                (
                    "/usr/lib64/ld-linux-x86-64.so.2",
                    "/usr/lib64/ld-linux-x86-64.so.2"
                ),
                (
                    "/usr/lib64/ld-linux-x86-64.so.2",
                    "/lib64/ld-linux-x86-64.so.2"
                ),
            ]
        );
    }
}
