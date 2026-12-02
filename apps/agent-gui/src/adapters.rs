use sha2::{Digest, Sha256};
use std::{fs, io, path::PathBuf};

const FILES: &[(&str, &[u8])] = &[
    ("claude.mjs", include_bytes!("../adapters/claude.mjs")),
    (
        "pi-permission.ts",
        include_bytes!("../adapters/pi-permission.ts"),
    ),
    ("package.json", include_bytes!("../adapters/package.json")),
    (
        "package-lock.json",
        include_bytes!("../adapters/package-lock.json"),
    ),
];

pub fn directory() -> io::Result<PathBuf> {
    if cfg!(debug_assertions) {
        let checkout = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("adapters");
        if checkout.join("claude.mjs").is_file() {
            return Ok(checkout);
        }
    }
    // Expose the SDK's lockfile in a user-writable directory. The app never installs packages.
    let base = rune::dirs::AppDirs::new("rune-agent-gui")
        .ok_or_else(|| io::Error::other("Missing app data directory"))?
        .data()
        .join("adapters");
    fs::create_dir_all(&base)?;
    let mut hash = Sha256::new();
    for (_, bytes) in FILES {
        hash.update(bytes);
    }
    let target = base.join(format!("{:x}", hash.finalize()));
    if target.is_dir() {
        return Ok(target);
    }
    let staging = base.join(format!(".staging-{}", opencode_kit::client::message_id()));
    fs::create_dir(&staging)?;
    let result = (|| {
        for (name, bytes) in FILES {
            fs::write(staging.join(name), bytes)?;
        }
        match fs::rename(&staging, &target) {
            Ok(()) => Ok(()),
            Err(_) if target.is_dir() => Ok(()),
            Err(e) => Err(e),
        }
    })();
    if staging.exists() {
        let _ = fs::remove_dir_all(&staging);
    }
    result?;
    Ok(target)
}
