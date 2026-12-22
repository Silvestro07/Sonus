fn main() {
    println!("cargo:rerun-if-changed=lang");
    // The room server is written once, in the configuration that Android uses too
    let config = std::fs::read_to_string("../app/config.py").expect("app/config.py");
    println!("cargo:rerun-if-changed=../app/config.py");
    for name in ["BROKER_HOST", "BROKER_PORT", "BROKER_WEBSOCKET_PORT", "BROKER_USERNAME", "BROKER_PASSWORD"] {
        let value = config.lines().find_map(|line| line.strip_prefix(name)?.trim_start().strip_prefix('=')).unwrap_or_else(|| panic!("{name} missing"));
        println!("cargo:rustc-env=SONUS_{name}={}", value.split('#').next().unwrap_or_default().trim().trim_matches('"'));
    }
    println!("cargo:rerun-if-changed=../assets/icon.ico");
    winresource::WindowsResource::new().set_icon("../assets/icon.ico").set("ProductName", "Sonus").set("FileDescription", "Sonus").compile().expect("icon");
    slint_build::compile_with_config("ui/main.slint", slint_build::CompilerConfiguration::new().with_style("fluent-dark".into()).with_bundled_translations("lang").with_default_translation_context(slint_build::DefaultTranslationContext::None)).unwrap();
}
