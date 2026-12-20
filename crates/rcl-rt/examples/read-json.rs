//! A small consumer of the JSON API. The pack profile must leave the YAML
//! parser out of a program that never reads YAML or binds scenario arguments.

use rcl_rt::func::json;
use rcl_rt::value::Type;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let source = std::env::args().nth(1).ok_or("pass a JSON document")?;
    let value = json::decode(&source, &Type::Any)?;
    println!("{}", json::encode(&value));
    Ok(())
}
