//! Windows resources shared by the two executables.

const PRODUCT_NAME: &str = "RWPI – Performance Insights";

pub fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (name, description) = match env!("CARGO_PKG_NAME") {
        "rwpi-app" => {
            println!("cargo:rerun-if-changed=resources/rwpi.rc");
            println!("cargo:rerun-if-changed=resources/rwpi.ico");
            embed_resource::compile("resources/rwpi.rc", embed_resource::NONE)
                .manifest_required()?;
            println!("cargo:rustc-env=RWPI_PRODUCT_NAME={PRODUCT_NAME}");
            ("rwpi", PRODUCT_NAME)
        }
        "rwpi-service" => ("rwpi-service", "RWPI – Performance Insights service"),
        other => return Err(format!("unknown executable package {other}").into()),
    };

    const RESOURCE: &str = "../windows-resources/version.rc";
    println!("cargo:rerun-if-changed={RESOURCE}");
    println!("cargo:rerun-if-env-changed=RWPI_BUILD_NUMBER");
    let revision = match std::env::var("RWPI_BUILD_NUMBER") {
        Ok(number) => number.parse::<u16>()?,
        Err(std::env::VarError::NotPresent) => 0,
        Err(e) => return Err(e.into()),
    };
    let mut version = env!("CARGO_PKG_VERSION").to_owned();
    if revision != 0 {
        version.push_str(&format!(".{revision}"));
    }
    // Window reuse compares this string with the other executable's ProductVersion.
    println!("cargo:rustc-env=RWPI_VERSION={version}");
    let defines = [
        format!("RWPI_PRODUCT_NAME=\"{PRODUCT_NAME}\""),
        format!("RWPI_NAME=\"{name}\""),
        format!("RWPI_FILENAME=\"{name}.exe\""),
        format!("RWPI_DESCRIPTION=\"{description}\""),
        format!("RWPI_VERSION=\"{version}\""),
        format!(
            "RWPI_VERSION_PARTS={},{},{},{revision}",
            env!("CARGO_PKG_VERSION_MAJOR").parse::<u16>()?,
            env!("CARGO_PKG_VERSION_MINOR").parse::<u16>()?,
            env!("CARGO_PKG_VERSION_PATCH").parse::<u16>()?,
        ),
    ];
    embed_resource::compile(RESOURCE, defines).manifest_required()?;
    Ok(())
}
