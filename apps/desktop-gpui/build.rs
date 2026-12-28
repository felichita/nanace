fn main() {
    println!("cargo:rerun-if-changed=../desktop/src-tauri/icons/icon.ico");
    #[cfg(windows)]
    winresource::WindowsResource::new()
        .set_icon("../desktop/src-tauri/icons/icon.ico")
        .compile()
        .expect("the program icon");
}
