fn main() -> Result<(), Box<dyn std::error::Error>> {
    prost_build::Config::new()
        .protoc_executable(protoc_bin_vendored::protoc_bin_path()?)
        .enum_attribute("tuigui.Packet.CodecId", "#[derive(strum::Display)]")
        .compile_protos(&["proto/message.proto"], &["proto"])?;
    Ok(())
}
