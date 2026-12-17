//! Windows resources shared by the two executables.

pub fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (name, description) = match env!("CARGO_PKG_NAME") {
        "rwpi-app" => {
            println!("cargo:rerun-if-changed=resources/rwpi.rc");
            println!("cargo:rerun-if-changed=resources/rwpi.ico");
            embed_resource::compile("resources/rwpi.rc", embed_resource::NONE)
                .manifest_required()?;
            ("rwpi", "Rust Windows Performance Insights")
        }
        "rwpi-service" => ("rwpi-service", "RWPI performance data service"),
        other => return Err(format!("unknown executable package {other}").into()),
    };

    const RESOURCE: &str = "../windows-resources/version.rc";
    println!("cargo:rerun-if-changed={RESOURCE}");
    let defines = [
        format!("RWPI_NAME=\"{name}\""),
        format!("RWPI_FILENAME=\"{name}.exe\""),
        format!("RWPI_DESCRIPTION=\"{description}\""),
        format!("RWPI_VERSION=\"{}\"", env!("CARGO_PKG_VERSION")),
        format!(
            "RWPI_VERSION_PARTS={},{},{},0",
            env!("CARGO_PKG_VERSION_MAJOR").parse::<u16>()?,
            env!("CARGO_PKG_VERSION_MINOR").parse::<u16>()?,
            env!("CARGO_PKG_VERSION_PATCH").parse::<u16>()?,
        ),
    ];
    embed_resource::compile(RESOURCE, defines).manifest_required()?;
    Ok(())
}
