// SPDX-License-Identifier: MPL-2.0

//! Verify FIB 0's longest matches against individual kernel route lookups.
use std::{
    collections::BTreeMap,
    io::Read,
    net::Ipv4Addr,
    process::{Command, Stdio},
};

type Result<T> = std::result::Result<T, &'static str>;
const UNKNOWN: &str = "route_unknown";

fn listing(program: &str, args: &[&str]) -> Result<String> {
    // The caller bounds the lifetime of the entire process group.
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| UNKNOWN)?;
    let mut text = String::new();
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(1_048_577)
        .read_to_string(&mut text);
    if read.is_err() || text.len() > 1_048_576 {
        let _ = child.kill();
        let _ = child.wait();
        return Err(UNKNOWN);
    }
    child
        .wait()
        .map_err(|_| UNKNOWN)?
        .success()
        .then_some(text)
        .ok_or(UNKNOWN)
}

fn lookup(host: &str, interface: &str, gateway: &str) -> Result<()> {
    let text = listing("/sbin/route", &["-n", "get", "-inet", host, "-fib", "0"])?;
    let mut fields = BTreeMap::new();
    for (key, value) in text.lines().filter_map(|line| line.split_once(':')) {
        if fields.insert(key.trim(), value.trim()).is_some() {
            return Err(UNKNOWN);
        }
    }
    let target = fields.get("route to").ok_or(UNKNOWN)?;
    if (*target != host && !(host == "default" && *target == "0.0.0.0"))
        || fields.get("fib").is_some_and(|fib| *fib != "0")
    {
        return Err(UNKNOWN);
    }
    if fields.get("interface") != Some(&interface)
        || (!gateway.starts_with("link#") && fields.get("gateway") != Some(&gateway))
    {
        return Err("route_mismatch");
    }
    let flags = fields
        .get("flags")
        .and_then(|f| f.strip_prefix('<')?.strip_suffix('>'))
        .ok_or(UNKNOWN)?;
    if !flags
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b"_,".contains(&b))
    {
        return Err(UNKNOWN);
    }
    if !flags.split(',').any(|f| f == "UP")
        || flags
            .split(',')
            .any(|f| matches!(f.trim(), "REJECT" | "BLACKHOLE" | "BROADCAST"))
    {
        return Err("route_rejected");
    }
    Ok(())
}

fn network(ip: Ipv4Addr, bits: u32) -> Ipv4Addr {
    Ipv4Addr::from(u32::from(ip) & u32::MAX.checked_shl(32 - bits).unwrap_or(0))
}

pub(super) fn inspect(interface: &str, hosts: &[Ipv4Addr]) -> Result<BTreeMap<String, String>> {
    let table = listing("/usr/bin/netstat", &["-rn", "-f", "inet", "-F", "0"])?;
    let mut rows = table
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.split_whitespace().collect::<Vec<_>>());
    if !table.ends_with('\n')
        || !matches!(
            rows.next().as_deref(),
            Some(["Routing", "tables"] | ["Routing", "tables", "(fib:", "0)"])
        )
        || rows.next().as_deref() != Some(&["Internet:"][..])
        || rows.next().as_deref()
            != Some(&["Destination", "Gateway", "Flags", "Netif", "Expire"][..])
    {
        return Err(UNKNOWN);
    }
    let mut routes = BTreeMap::new();
    for row in rows {
        let [dest, gateway, flags, device, rest @ ..] = row.as_slice() else {
            return Err(UNKNOWN);
        };
        if !(rest.is_empty() || rest.len() == 1 && rest[0].parse::<u64>().is_ok())
            || !(gateway.parse::<Ipv4Addr>().is_ok()
                || gateway
                    .strip_prefix("link#")
                    .is_some_and(|n| n.parse::<u32>().is_ok()))
            || !flags
                .bytes()
                .all(|b| b.is_ascii_alphabetic() || b"123".contains(&b))
            || !device
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err(UNKNOWN);
        }
        let (addr, len) = match *dest {
            "default" => ("0.0.0.0", "0"),
            d => d.split_once('/').unwrap_or((d, "32")),
        };
        let ip = addr.parse::<Ipv4Addr>().map_err(|_| UNKNOWN)?;
        let bits = len.parse::<u32>().map_err(|_| UNKNOWN)?;
        if bits > 32 || network(ip, bits) != ip {
            return Err(UNKNOWN);
        }
        routes
            .entry((bits, ip))
            .and_modify(|r| *r = None)
            .or_insert(Some((*gateway, *flags, *device)));
    }
    if routes.is_empty() {
        return Err(UNKNOWN);
    }
    let mut selected = BTreeMap::new();
    let mut verify = |host: String, key| {
        let (gateway, flags, device) = routes
            .get(&key)
            .ok_or("route_missing")?
            .ok_or("route_ambiguous")?;
        if device != interface {
            return Err("route_mismatch");
        }
        if !flags.contains('U') || flags.contains(['R', 'B', 'b']) {
            return Err("route_rejected");
        }
        selected.insert(host, gateway.to_owned());
        Ok(())
    };
    let default = (0, Ipv4Addr::UNSPECIFIED);
    if routes.contains_key(&default) {
        verify("default".into(), default)?;
    }
    for host in hosts {
        let key = (0..=32)
            .rev()
            .map(|bits| (bits, network(*host, bits)))
            .find(|key| routes.contains_key(key))
            .ok_or("route_missing")?;
        verify(host.to_string(), key)?;
    }
    for (host, gateway) in &selected {
        lookup(host, interface, gateway)?;
    }
    Ok(selected)
}
