//! Compiles `proto/admin.proto` with the `protoc` the build vendors
//! (BACKLOG SQ-76): no system package is required of a builder.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = prost_build::Config::new();
    config.protoc_executable(protoc_bin_vendored::protoc_bin_path()?);
    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_with_config(config, &["proto/admin.proto"], &["proto"])?;
    Ok(())
}
