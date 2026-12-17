# Monitor dummynet on FreeBSD

Build with `cargo build --release --locked --no-default-features --features toml,irtt`. Keep your existing shaper and firewall rules. FreeBSD simulates every rate change, including the startup minimum. The daemon skips rate restoration on exit. It rejects `network.dummynet_control = true`.

Use the [sample TOML](../dist/unravel.toml) with your own reflectors and replace its network table. Run `unravel --instance wan --config wan.toml --check-config` to check the file. This checks the configuration offline.

With pipe IDs, run as root outside a jail on FreeBSD 15 amd64 with dummynet loaded. At startup the daemon reads each existing FQ-CoDel or CAKE scheduler and its internal FIFO. It logs the scheduler and configured bandwidth in bit/s (zero means unlimited). The two reads are separate snapshots. Verify traffic direction, firewall rules and queue mappings separately.

An inaccessible or missing pipe, unsupported scheduler, inconsistent pair or incomplete reply stops startup, even in dry-run mode. Each reply must fit in 4 KiB with 136 bytes to spare. Large child lists and masked schedulers with many active instances can exceed that limit. Omit pipe IDs to monitor interface counters alone.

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

## Publish monitor status

For the `unravel` instance only, set `status_file = true` under `[output]`. The option defaults to false. Keep `output.folder` on persistent storage for law state and optional CSV statistics.

The daemon replaces `/var/run/unravel/status.json` (root:wheel, 0600) once per second. It creates the directory with mode 0700 if absent, requires root:wheel ownership, rejects group or other write access and locks the directory for one publisher. An unsafe destination or failed write stops the monitor.

Version 1 reports observed RX/TX and simulated proposals in decimal kbit/s. Each direction's proposal and signed excess delay stay null until the law reports delay. They expire together after twice the slower probe or traffic interval, bounded to 1–3 seconds. SQMA also accounts for its minimum change interval. Disabled directions, commanded and verified rates, health and unavailable samples are null. The reflector total counts active assignments, including those still starting.

Read only while the service runs. Reject future timestamps, unknown sample age or a combined age above 3000 ms. Add `sample_age_ms` to the time since `timestamp_ms` (Unix milliseconds). The sequence restarts at zero per process.
