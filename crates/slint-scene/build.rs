fn main() {
    // The scene is only compiled with the `scene` feature; a workspace build without it
    // must not run the Slint compiler over a UI no binary will use.
    if std::env::var_os("CARGO_FEATURE_SCENE").is_some() {
        slint_build::compile("ui/scene.slint").expect("ui/scene.slint compiles");
    }
}
