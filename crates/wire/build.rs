fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = prost_build::Config::new();
    config.enum_attribute("tuigui.Packet.CodecId", "#[derive(strum::Display)]");
    // The Nix build provides `PROTOC`; a plain cargo build falls back to the
    // vendored binary.
    if std::env::var_os("PROTOC").is_none() {
        config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    }
    config.compile_protos(&["proto/message.proto"], &["proto"])?;
    Ok(())
}
