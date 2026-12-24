# Monitor dummynet on FreeBSD

Build with `cargo build --release --locked --no-default-features --features toml,irtt`. Keep your existing shaper and firewall rules. The default build simulates every rate change, including the startup minimum. The daemon skips rate restoration on exit. It rejects `network.dummynet_control = true`.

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

## Experimental control in an isolated VM

The optional `dummynet-control` feature adds a CAKE writer for FreeBSD 15.1 amd64. Default builds omit it. Use a disposable VM with an existing, compatible CAKE module and exclusive shaper ownership. Stock FreeBSD does not supply this module.

- Configure two distinct CAKE pipes on one interface. Route each direction through one dedicated queue. Direct pipe rules bypass CAKE.
- Set `network.download_queue` and `network.upload_queue` to the distinct queue IDs (1–65535) on the corresponding pipes. The daemon refuses a replacement queue with a different ID, even on the same pipe. Omit queue IDs in monitor mode.
- Use `kern.hz=1000` and a pipe delay of 0 or 1 ms. The writer preserves each delay through rate changes and restore. Keep scheduler masks, burst and profiles off. Use whole kbit/s with `1 <= minimum <= base <= maximum <= 4294967`. Set both maximum percentages. Each pipe and its internal FIFO must start at the configured base.
- Set top-level `dry_run = false` and `network.dummynet_control = true`. The law must sample traffic at least twice per second. A dry run with control enabled fails validation.
- Keep firewall rules, routing and the shaper fixed throughout the run. Stop before Apply, reload or failover. The os-cake lock covers cooperating wrapper operations only. A scheduler replacement can preserve the link ID. Stock dummynet cannot reject a concurrent write between the check and update.

The daemon checks both links, the FIFO pairings and queue settings around each change and once per second while the law runs. Failed periodic verification stops control without restoring either pipe. The kernel replaces a whole link and resets credit. Each direction changes separately. Readback confirms configured bandwidth. Measure delivery separately.

On a change away from base, the writer assigns a nonzero `dn_link.oid.id` and verifies it on both the base and FIFO links. Stock `dnctl` sends zero on link configuration, even if the rate stays the same. Returning to base clears the ID. This marker detects replacement and grants no exclusive access.

Control status uses `mode = "control"` and a per-run `control_session` identifier. The daemon clears this snapshot on handled exit unless it cannot acquire the CAKE lock before restoring rates. Each direction reports the last successful command in `commanded_kbps` (null until the first change), and the latest readback in `verified_kbps`. Proposal and interface counters retain their monitor meanings.

On INT, TERM or sampler failure, the daemon stops new requests and attempts to restore both base rates while ownership checks still pass. A crash, conflicting update or failed write can leave reduced rates in place. Confirm the old process has exited and check ownership before reapplying the static shaper. Verify both rates before restarting. The standalone daemon cannot recover after a crash. The [experimental OPNsense plugin](../dist/opnsense/README.md) can restore the two configured pipes after a crash if the writer recognizes the session markers for the live rates, the session snapshot is at most 90 seconds old and the configuration still matches. The same checks apply if lock contention prevents a shutdown restore. Other failed shutdown restores require manual recovery. Concurrent reloads remain unsupported.
