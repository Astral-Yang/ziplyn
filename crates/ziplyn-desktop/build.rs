fn main() {
    println!("cargo:rerun-if-changed=ziplyn.rc");
    println!("cargo:rerun-if-changed=../../packaging/icons/icon.ico");
    #[cfg(windows)]
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        embed_resource::compile("ziplyn.rc", embed_resource::NONE)
            .manifest_optional()
            .unwrap();
    }
}
