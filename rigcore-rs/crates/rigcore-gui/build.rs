fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo:rerun-if-changed=assets/rigcore.ico");
        println!("cargo:rerun-if-changed=app.manifest");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/rigcore.ico");
        res.set("ProductName", "RigCore");
        res.set("FileDescription", "RigCore — Unified PC Hardware Controller");
        res.set("OriginalFilename", "RigCore.exe");
        res.set("InternalName", "RigCore");
        res.set_manifest_file("app.manifest");
        if let Err(e) = res.compile() {
            println!("cargo:warning=winresource compile failed: {e}");
        }
    }
}
