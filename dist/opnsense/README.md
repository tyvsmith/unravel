# os-unravel for OPNsense

This fork pairs a native OPNsense plugin with the FreeBSD build of unRAVEL.
The standard package monitors one WAN. The daemon simulates rate changes
and has no dummynet writer. Keep your static shaper enabled.

**The experimental build is for isolated VMs only.** A firewall reload
can replace a pipe between inspection and update. An interrupted writer
can leave a reduced cap behind. Neither package creates rules or installs
a kernel module.

## Build and install

Stop control before changing either package. Pair plugin 0.10 with
unRAVEL 0.7.0.20261222_4. On `package_mismatch`, install the matching
version and variant, then retry Stop. A mismatched pair can stop the
daemon but may fail to verify static rates. Removal still completes
and warns if cleanup fails.

1. Build the [FreeBSD port](../freebsd/README.md) with the matching OPNsense
   ports tree. Use the Lua build for both algorithms.
2. In a clean OPNsense plugins checkout matching your test image, copy
   this directory's `net/unravel` into `net/`. Install the matching daemon on the builder first.
   From the plugins root run
   `make -C net/unravel check package`. Keep the package in
   `net/unravel/work/pkg/` alongside the matching daemon package.
3. Record SHA256 checksums on the builder and verify both files after
   transfer. Install the daemon first with `pkg add`, then install
   `os-unravel`. Run `pkg check -s unravel os-unravel`. Leave
   `unravel_enable` off in rc.conf. The plugin manages the service.
4. For CAKE, install os-cake and the module matching the running kernel
   separately. Confirm the overrides are active on the intended pipes.
   The plugin checks the selected bindings. It cannot verify every
   scheduler parameter or guarantee that traffic passes through them.

## Configure

Under **Services → Unravel → Settings**, enable unRAVEL and select one
WAN. Supply three to six distinct IPv4 reflectors you may probe. Their
routes and the default IPv4 route must use that WAN. Without a default
route, each reflector needs an explicit route.

Select the existing download and upload shaping rules. Use dedicated
queues on separate unmasked pipes. For os-cake select CAKE over a saved
FQ-CoDel pipe. Enter the static rates in kbit/s and the minimum and
maximum as percentages of each base. Leave **Control CAKE rates** off.

SQMA is the default. **SQMA fast** sets both intervals to 100 ms and both
delay thresholds to 5 ms. One delay spike can trigger several cuts while
the delay estimate decays. This experimental profile ignores reflector
samples aged 200 ms or more. Losing all usable samples can drive both
rates to minimum. The FreeBSD writer stops after a one-second traffic
sample gap. Validate on your link before enabling control.

The Lua option runs the bundled
cake-autorate script. Neither algorithm selects the packet scheduler.
Monitor proposals assume changes took effect. They are simulations,
not recommended static rates.

Save, then open **Service** and select **Validate**. **Apply** starts
or restarts an enabled service. **Stop** leaves the saved settings intact.
Saving edits without applying can stop active control. Monitoring continues.
Status uses the latest sample. Diagnostics and the control guard also check
live routes and firewall rules.
Boot startup is opt-in and applies only to monitoring.

Use **Status** or the dashboard widget to inspect recent samples. Give
operators only the permissions they need. Viewing status, editing settings
and operating the service have separate privileges. Check the system log
for guard stops and daemon errors.

## Experimental VM checks

Build both packages with `UNRAVEL_CONTROL=yes`. The plugin builder needs
os-cake and the experimental daemon installed. Use
`unravel-experimental` in place of the standard daemon on a fresh guest.
The [writer requirements](../../docs/freebsd.md#experimental-control-in-an-isolated-vm)
apply. Enable control only with exclusive ownership of both pipes.
Stop before changing any route, firewall rule or shaper setting.
The plugin manages one primary WAN. OPNsense handles failover. The
plugin never copies the primary rates to a backup. Gateway and address
events trigger route checks, with cron as a once-a-minute fallback.
If the default route moves to the backup or a reflector loses its primary
route, the guard stops control and checks both static rates.

The guard can resume after the original routes and gateways return.
It rechecks settings, the generated file, rules and pipe bindings first.
Stop cancels a pending restart. For a new gateway, verify the route and
use Stop, Validate and Start. Policy routing that bypasses the IPv4
routing table is outside these checks.

If uploads arrive out of order, stop control and set **Delay** to 1 ms
on the upload pipe in the OPNsense shaper. Apply before restarting.
This adds one timer tick at `kern.hz=1000` and keeps new arrivals from
bypassing a batch waiting for transmission. The plugin leaves the
configured delay in place on Stop and uninstall.

If only download capacity varies, set both upload limits to 100% of a
sustainable static rate. This keeps SQMA from starting upload below that
rate and dropping more packets as it ramps up under load. Download stays
adaptive. If upload capacity falls below the static rate, this setup
cannot reduce the upload cap to control latency.

Configured bandwidth readback does not measure delivered throughput.
The daemon checks both pipes once per second even when rates stay
constant. If verification fails, it stops without restoring the rates
and removes its control snapshot.

If the CAKE lock stays busy for 200 ms before shutdown can restore
either rate, the daemon keeps its last control snapshot. The guard can
then use the same recovery checks as after a crash.

If SQMA reports no delay in either direction for 30 seconds, the next
guard check stops control and verifies both static rates. With the
minute timer this can take about 90 seconds from the start of the
outage. Both rates can stay at minimum in the meantime. If the routes
stay unchanged, check the reflectors and use **Start** when they return.

After a controller crash, the guard runs within a minute under normal
cron operation. Uninstall also checks for a crash. If both rates already
match the static limits, the plugin clears the session without a reload.

For a completed control session, the plugin checks the process has
exited and verifies the saved settings, rules and CAKE bindings.
It makes one attempt to restore only the configured pipes. The daemon
takes the writer lock and checks that each nonstatic rate carries the
current session’s link ID for that rate. It verifies both delays. A missing snapshot or one
older than 90 seconds blocks the attempt. After a verified crash restore,
the next guard can restart once. A second crash leaves control stopped
until a manual start. Stop or uninstall cancels the restart. Recovery can restore static rates on the primary during failover.
Restart waits for the original routes. If a reload or interface reset
stops the daemon and the guard never observes a route change, use Start
after checking the new bindings.

A normal `dnctl` link rewrite clears the ID even at the same rate.
A scheduler replacement can preserve it. Another writer can still race
the final check, and the two directions change separately. Keep exclusive
access to the shaper until recovery finishes.

If the warning persists, confirm the controller has exited and check
ownership of both pipes. Reapply the intended static configuration in
OPNsense if needed. Use Stop to verify the rates before starting again.
A crash before the first snapshot or a changed configuration can require
this manual step. Never overwrite an unfamiliar pipe to clear a warning.

## Upgrade or remove

For a planned upgrade or removal, stop through **Service** first. Confirm the daemon exited and both
static limits are correct. Save the configuration and both matching
packages before replacing either. For rollback, remove the plugin
before the daemon, reinstall the prior pair and restore the matching
configuration. Validate before restarting. To uninstall, run
`pkg delete os-unravel` followed by `pkg delete unravel` or
`pkg delete unravel-experimental` as appropriate.

Removal continues even if cleanup fails. The uninstall hook asks the
managed daemon to stop and checks the static rates. After a crash, the
last limits can remain in effect even after the plugin disappears.
If cleanup warns, confirm the controller has exited and verify the pipe
assignments and both rates in the shaper. Reapply the saved static
configuration only if those pipes still belong to this setup.
