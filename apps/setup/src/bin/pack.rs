//! rustcord-pack.exe: a build step, not something to ship. It makes the
//! installer: a copy of the setup program with the release rustcord.exe and
//! the uninstaller (from the setup program's folder, target\release)
//! appended as a ZIP archive, which the setup program unpacks (see
//! rustcord_setup::archive). Compressed, they take less than half the room.
//! build-installer.cmd runs it:
//!   rustcord-pack.exe <setup program> <installer to write>

#[cfg(not(windows))]
fn main() {
    eprintln!("RustCord's installer is for Windows.");
}

#[cfg(windows)]
fn main() {
    use rustcord_setup::{archive, EXE, UNINSTALLER};
    use std::path::{Path, PathBuf};
    let args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let [setup, out] = &args[..] else {
        eprintln!("usage: rustcord-pack <setup program> <installer to write>");
        std::process::exit(2);
    };
    let read = |p: &Path| std::fs::read(p).unwrap_or_else(|e| panic!("can't read {}: {e}", p.display()));
    let dir = setup.parent().unwrap_or(Path::new("."));
    let programs = [EXE, UNINSTALLER].map(|name| (name, read(&dir.join(name))));
    let files: Vec<(&str, &[u8])> = programs.iter().map(|(name, bytes)| (*name, bytes.as_slice())).collect();
    let mut installer = read(setup);
    let setup_len = installer.len();
    archive::append(&mut installer, &files).expect("packing");
    std::fs::write(out, &installer).unwrap_or_else(|e| panic!("can't write {}: {e}", out.display()));
    let mb = |n: usize| n as f64 / 1048576.0;
    let unpacked: usize = programs.iter().map(|(_, bytes)| bytes.len()).sum();
    println!("{}: setup {:.1} MB + programs {:.1} MB packed into {:.1} MB", out.display(), mb(setup_len), mb(unpacked), mb(installer.len() - setup_len));
}
