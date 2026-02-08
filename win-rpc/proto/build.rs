fn main() -> Result<(), Box<dyn std::error::Error>> {
    tonic_build::configure()
        .build_server(true)
        .build_client(true)
        .compile_protos(
            &[
                "protos/types.proto",
                "protos/rpc_service.proto",
                "protos/health.proto",
            ],
            &["protos/"],
        )?;
    Ok(())
}
