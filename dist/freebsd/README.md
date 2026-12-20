# FreeBSD port

The default package, `unravel`, includes SQMA, the bundled Lua law, ICMP
and IRTT. It can inspect dummynet on FreeBSD 15 amd64. The rate writer is
absent. The service starts disabled.

## Prepare an offline build

Use a clean checkout. The script packages the current Git commit and ignores
local edits. Use Bash, Git, GNU tar, gzip, GNU coreutils and Rust with Cargo.
The reference build uses Rust 1.100.1, GNU tar 1.35 and gzip 1.15.

On a preparation host, populate the Cargo cache once with
`cargo fetch --locked`. Then run from the repository root, with an unused
output path.

```sh
dist/freebsd/prepare-distfile.sh /tmp/unravel-port
```

The output contains `net/unravel` and `distfiles`. The script records
the source commit in `net/unravel/source.mk`, vendors the locked sources
and records the archive checksum and size in `net/unravel/distinfo`.
Rebuilds with the same inputs should give identical archive checksums.
Keep the generated port and archive together.

## Build the package

Use a clean amd64 VM with the target system's ports tree, pkg and Rust.
For OPNsense, use its matching ports tree. Copy the generated
`net/unravel` directory into `/usr/ports/net/` and the archive into
`/usr/ports/distfiles/`. On the disconnected builder, run

```sh
cd /usr/ports/net/unravel
export BATCH=yes
make checksum
make clean
make stage check-plist stage-qa package
sha256 "$(make -v PKGFILE)"
```

For isolated experiments only, set `UNRAVEL_CONTROL=yes` for **every**
make invocation, including the plugin build. Start with a clean builder.
This produces `unravel-experimental`, which conflicts with `unravel`.
Compiling control support does not enable it in the configuration.

## Install and stop

Verify the package checksum before installation. On a clean test VM, run

```sh
pkg add /path/to/unravel-version.pkg
pkg check -s unravel
service unravel rcvar
```

For os-unravel, leave `unravel_enable` off and let the plugin create
`/usr/local/etc/unravel.toml`. The port installs only the sample.

For standalone use, copy `/usr/local/etc/unravel.toml.sample` to that
path if unused. Keep it owned by root with mode 0600. Set your interfaces,
rates and reflector addresses. The sample addresses are placeholders.
The service runs as root. Use only trusted Lua files.

```sh
/usr/local/bin/unravel --instance unravel --config /usr/local/etc/unravel.toml --check-config
service unravel onestart
service unravel onestatus
service unravel onestop
```

Check syslog after startup. Configuration validation skips Lua initialization.
Stop through the plugin when it owns the service. Before upgrading,
removing or rolling back, confirm the process has exited and
`/var/run/unravel.pid` is gone. A stop timeout requires process and
supervisor inspection. Keep the prior package and matching configuration
for rollback. Reinstall with `pkg add -f /path/to/prior.pkg` and restore
the saved configuration before starting. Removing the standalone package
leaves the live TOML and state under `/var/db/unravel` on disk.
