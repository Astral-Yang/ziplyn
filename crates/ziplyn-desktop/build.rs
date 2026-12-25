fn main() {
    println!("cargo:rerun-if-changed=ziplyn.rc");
    println!("cargo:rerun-if-changed=ziplyn.manifest");
    println!("cargo:rerun-if-changed=../../packaging/icons/icon.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    println!("cargo:rerun-if-env-changed=ZIPLYN_RELEASE_VERSION");
    let ver = std::env::var("ZIPLYN_RELEASE_VERSION")
        .unwrap_or_else(|_| std::env::var("CARGO_PKG_VERSION").unwrap());
    println!("cargo:rustc-env=ZIPLYN_VERSION={ver}");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let files_dir = std::path::Path::new("../../packaging/icons/files");
        if let Ok(rd) = std::fs::read_dir(files_dir) {
            let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for path in entries {
                if path.extension().and_then(|s| s.to_str()) == Some("ico") {
                    println!("cargo:rerun-if-changed={}", path.display());
                }
            }
        }
        let mut nums = ver.split('.').map(|p| {
            p.split('-')
                .next()
                .unwrap_or("0")
                .parse::<u16>()
                .unwrap_or(0)
        });
        let major = nums.next().unwrap_or(1);
        let minor = nums.next().unwrap_or(0);
        let patch = nums.next().unwrap_or(0);
        let defines = [
            format!("VER_MAJOR={major}"),
            format!("VER_MINOR={minor}"),
            format!("VER_PATCH={patch}"),
            format!("VER_STR={ver}"),
        ];
        embed_resource::compile("ziplyn.rc", &defines)
            .manifest_required()
            .unwrap();
    }
}
