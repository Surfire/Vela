fn resolve_default_build_number() -> String {
    if let Ok(raw) = std::env::var("VELA_BUILD_NUMBER") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
            return trimmed.to_string();
        }
    }
    if let Ok(gradle) = std::fs::read_to_string("../android/app/build.gradle.kts") {
        for line in gradle.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("versionCode")
                && let Some(eq_rest) = rest.trim().strip_prefix('=')
            {
                let digits = eq_rest.trim();
                if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                    return digits.to_string();
                }
            }
        }
    }
    "27".to_string()
}

fn resolve_release_version() -> String {
    if let Ok(raw) = std::env::var("VELA_RELEASE_VERSION") {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.8.1".to_string())
}

fn main() {
    println!("cargo:rerun-if-changed=assets/vela.ico");
    println!("cargo:rerun-if-changed=assets/vela-win.manifest");
    println!("cargo:rerun-if-changed=../android/app/build.gradle.kts");
    println!("cargo:rerun-if-env-changed=VELA_RELEASE_VERSION");
    println!("cargo:rerun-if-env-changed=VELA_BUILD_NUMBER");

    let app_version = resolve_release_version();
    let app_build = resolve_default_build_number();
    println!("cargo:rustc-env=VELA_APP_VERSION={app_version}");
    println!("cargo:rustc-env=VELA_APP_BUILD={app_build}");

    #[cfg(windows)]
    {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/vela.ico", "1");
        res.set_manifest(include_str!("assets/vela-win.manifest"));
        res.set("ProductName", "Vela Host");
        res.set("ProductVersion", &app_version);
        res.set("FileDescription", "Vela Remote Desktop Host");
        res.set("LegalCopyright", "Copyright (c) 2026 Surfire");
        if let Err(err) = res.compile() {
            panic!("failed to compile Windows icon/version/manifest resource: {err}");
        }
    }
}
