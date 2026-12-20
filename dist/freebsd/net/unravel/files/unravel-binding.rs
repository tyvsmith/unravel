// SPDX-License-Identifier: MPL-2.0
//! Inspect the configured pipe and queue without querying scheduler parameters.
#[path = "../platform/dummynet.rs"]
mod dn;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let pipe = args.next().ok_or("missing pipe")?.parse()?;
    let queue = args.next().ok_or("missing queue")?.parse()?;
    if args.next().is_some() {
        return Err("extra arguments".into());
    }
    let (scheduler, mask, weight, rate) = dn::binding(pipe, queue)?;
    println!("{scheduler} {mask} {weight} {rate}");
    Ok(())
}
