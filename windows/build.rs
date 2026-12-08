fn main() {
    println!("cargo:rerun-if-changed=assets/vela.ico");
    println!("cargo:rerun-if-changed=assets/vela-win.manifest");
    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/vela.ico", "1");
        res.set_manifest(include_str!("assets/vela-win.manifest"));
        res.set("ProductName", "Vela Host");
        res.set("FileDescription", "Vela Remote Desktop Host");
        res.set("LegalCopyright", "MIT License");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows icon/version/manifest resource: {err}");
        }
    }
}
