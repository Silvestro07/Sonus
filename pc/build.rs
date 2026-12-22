fn main() {
    println!("cargo:rerun-if-changed=lang");
    slint_build::compile_with_config("ui/main.slint", slint_build::CompilerConfiguration::new().with_style("fluent-dark".into()).with_bundled_translations("lang")).unwrap();
}
