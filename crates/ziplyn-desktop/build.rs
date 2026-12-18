fn main() {
    println!("cargo:rerun-if-changed=ziplyn.rc");
    println!("cargo:rerun-if-changed=../../packaging/icons/icon.ico");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");

    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo:rerun-if-changed=../../packaging/icons/files");
        let ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.0.0".to_string());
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
            .manifest_optional()
            .unwrap();
    }
}
