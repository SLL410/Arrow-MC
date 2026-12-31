#![forbid(unsafe_code)]
//! Arrow v5 Minecraft 26.3 Server Binary.

use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    if std::env::args().any(|arg| arg == "--engine-id") {
        println!("{}", arrow_engine::ENGINE_ID);
        return Ok(());
    }
    println!("arrow-server ({}) day-0 scaffold", arrow_engine::ENGINE_ID);
    Ok(())
}
