fn main() {
    #[cfg(windows)]
    {
        let out = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
        let def = out.join("exports.def");
        std::fs::write(
            &def,
            "EXPORTS\n    DllGetClassObject PRIVATE\n    DllCanUnloadNow PRIVATE\n",
        )
        .expect("write exports.def");
        println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def.display());
    }
}
