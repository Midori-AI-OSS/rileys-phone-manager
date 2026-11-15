use std::env;
use std::fs;
use std::path::PathBuf;

fn main() {
    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"));
    let defaults_dir = manifest_dir.join("defaults/app-settings");
    println!("cargo:rerun-if-changed=defaults/app-settings");

    let mut files = fs::read_dir(&defaults_dir)
        .unwrap_or_else(|error| {
            panic!(
                "cannot read embedded app-settings directory {}: {error}",
                defaults_dir.display()
            )
        })
        .map(|entry| entry.expect("read app-settings directory entry").path())
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .is_some_and(|extension| extension == "toml")
        })
        .collect::<Vec<_>>();
    files.sort();

    let mut generated = String::from("pub const EMBEDDED_APP_SETTINGS: &[(&str, &str)] = &[\n");
    for path in files {
        let package = path
            .file_stem()
            .and_then(|value| value.to_str())
            .expect("app-settings filenames use UTF-8 package IDs");
        let relative = path
            .strip_prefix(&manifest_dir)
            .expect("app-settings file is inside the Cargo package");
        println!("cargo:rerun-if-changed={}", relative.display());
        let contents = fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
        generated.push_str(&format!("    ({package:?}, {contents:?}),\n"));
    }
    generated.push_str("];\n");

    let output =
        PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR")).join("app_settings.rs");
    fs::write(&output, generated)
        .unwrap_or_else(|error| panic!("cannot write {}: {error}", output.display()));
}
