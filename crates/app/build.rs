fn main() {
    #[cfg(windows)]
    winresource::WindowsResource::new().set_icon("assets/icon.ico").compile().expect("the icon should embed");
    println!("cargo:rerun-if-changed=assets/icon.ico");
}
