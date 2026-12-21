# os-unravel for OPNsense

This fork pairs a native OPNsense plugin with the FreeBSD build of unRAVEL.
The standard package monitors one WAN. The daemon simulates rate changes
and has no dummynet writer. Keep your static shaper enabled.

**The experimental build is for isolated VMs only.** A firewall reload
can replace a pipe between inspection and update. An interrupted writer
can leave a reduced cap behind. Neither package creates rules or installs
a kernel module.

## Build and install

Upgrade both packages together. Plugin 0.4 uses the `--binding` command
from unRAVEL 0.7.0.20261220.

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

SQMA is the built-in default. The Lua option runs the bundled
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
Avoid automatic reconfiguration, multi-WAN and failover.

If only download capacity varies, set both upload limits to 100% of a
sustainable static rate. This keeps SQMA from starting upload below that
rate and dropping more packets as it ramps up under load. Download stays
adaptive. If upload capacity falls below the static rate, this setup
cannot reduce the upload cap to control latency.

Configured bandwidth readback does not measure delivered throughput.
The daemon checks both pipes once per second even when rates stay
constant. If verification fails, it stops without restoring the rates
and removes its control snapshot.

After a controller crash, the guard runs within a minute under normal
cron operation. Uninstall also checks for a crash. If both rates already
match the static limits, the plugin clears the session without a reload.

For a completed control session with reduced or raised rates, the plugin
checks that the process has exited and the saved settings, routes, rules
and CAKE bindings still match. Both live rates must match the last verified
pair from the same control session. A missing snapshot or one older than
90 seconds blocks recovery. This allows one minute for cron plus scheduling
delay. A change after the final check can still race the reload.

The plugin makes at most one attempt to reload the
applied shaper configuration. Firewall rules stay in place. This affects the entire shaper and
can interrupt other traffic. It verifies both rates and leaves control
stopped. Monitor sessions never trigger this reload.

If the warning persists, confirm the controller has exited and check
ownership of both pipes. Reapply the intended static configuration in
OPNsense if needed. Use Stop to verify the rates before starting again.
An interrupted startup or a changed configuration can require this manual
step. Never overwrite an unfamiliar pipe to clear a warning.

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
