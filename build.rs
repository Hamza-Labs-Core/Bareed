use std::{env, path::PathBuf};

fn main() {
    let translations = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("assets/translations");
    println!("cargo:rerun-if-changed=assets/translations");
    let config = slint_build::CompilerConfiguration::new()
        .with_edition((1, 19))
        .with_bundled_translations(&translations)
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("src/ui/application.slint", config).unwrap();
    if env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    // Resource 101 is the app icon: the executable, the window and the tray use it.
    println!("cargo:rerun-if-changed=website/bareed.ico");
    let icon = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("website/bareed.ico");
    let script = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("bareed.rc");
    let quoted = icon.display().to_string().replace('\\', "\\\\");
    std::fs::write(&script, format!("101 ICON \"{quoted}\"\n")).unwrap();
    embed_resource::compile(&script, embed_resource::NONE)
        .manifest_required()
        .expect("Unable to compile the Windows icon resource");
}
