# Monitor dummynet on FreeBSD

Build with `cargo build --release --locked --no-default-features --features toml,irtt`. Keep your existing shaper and firewall rules. FreeBSD simulates every rate change, including the startup minimum. The daemon skips rate restoration on exit. It rejects `network.dummynet_control = true`.

Use the [sample TOML](../dist/unravel.toml) with your own reflectors and replace its network table. Run `unravel --instance wan --config wan.toml --check-config` to check the file. Pipe IDs identify the intended targets. This version does not inspect or modify them. Verify mappings separately.

## Monitor interface counters alone

Existing configurations without pipe IDs keep calculating rates, even with `dry_run = false`.

```toml
[network]
download_interface = "em0"
upload_interface = "em0"
download_base_kbits = 50000
upload_base_kbits = 10000
```

## Configure both directions

Use a distinct existing pipe number from 1 through 65535 for each enabled direction on one WAN. Linux and macOS reject pipe IDs.

```toml
[network]
download_interface = "em0"
upload_interface = "em0"
download_pipe = 42
upload_pipe = 43
download_base_kbits = 50000
upload_base_kbits = 10000
download_max_percent = 120
upload_max_percent = 120
```

## Configure download only

Set the unused interface to `"none"` and omit its pipe. For upload only, swap download and upload throughout this example.

```toml
[network]
download_interface = "em0"
upload_interface = "none"
download_pipe = 42
download_base_kbits = 50000
download_max_percent = 120
```

## Interpret the readings

- Startup metrics and status report effective dry-run mode even when older FreeBSD configurations set `dry_run = false`.
- Rate metrics show simulated limits in kbit/s. Traffic samples use interface RX and TX bytes. RX can include packets dropped later by the shaper.
- SQMA and the experimental Lua law calculate rates independently of the scheduler. The bundled cake-autorate script needs explicit maxima and assumes 1500-byte packets when wire size is unavailable.
