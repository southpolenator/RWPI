//! Embeds the program icon (`resources/rwpi.rc`) into `rwpi.exe`. Does nothing when
//! not targeting Windows.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=resources/rwpi.rc");
    println!("cargo:rerun-if-changed=resources/rwpi.ico");
    embed_resource::compile("resources/rwpi.rc", embed_resource::NONE).manifest_required()?;
    Ok(())
}
