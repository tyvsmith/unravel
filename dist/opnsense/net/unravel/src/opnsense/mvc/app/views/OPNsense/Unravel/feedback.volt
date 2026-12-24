<div id="feedback" role="status" class="alert" style="display:none">
    <span id="message"></span>
    <span id="recovery">
        {{ lang._('Select Stop on the Service page. If refused, have an administrator verify service ownership before using') }}
        <code>service unravel onestop</code>. {{ lang._('After the process and its pidfile are gone, retry Stop.') }}
    </span>
    <span id="rates">
        {{ lang._('Select Stop to cancel automatic restart. Confirm that the controller has exited and both pipes still belong to this WAN. Check both static rates, reapply the static shaper if necessary, then retry Stop.') }}
    </span>
</div>
<script>
function showFeedback(reason, success = false) {
    const messages = {
        valid: "{{ lang._('Saved settings and live bindings passed validation.') }}",
        started: "{{ lang._('Service started. Check the Status page for measurements.') }}",
        stopped: "{{ lang._('Service stopped.') }}",
        disabled: success ? "{{ lang._('Service disabled and stopped.') }}" : "{{ lang._('Enable unRAVEL in Settings first.') }}",
        already_running: "{{ lang._('Service already running. Use Apply to restart with saved settings.') }}",
        busy: "{{ lang._('Another operation is in progress. Wait for it to finish.') }}",
        pending_apply: "{{ lang._('Apply the saved settings on the Service page.') }}",
        package_mismatch: "{{ lang._('Install the matching unRAVEL daemon version and package variant.') }}",
        control_config_rejected: "{{ lang._('Check rate limits and daemon support for control. Clear Control CAKE rates for monitor mode.') }}",
        control_requires_cake_pair: "{{ lang._('Select a dedicated pipe with an enabled os-cake override in each direction.') }}",
        scheduler_fallback: "{{ lang._('Check the active scheduler and the os-cake override for each selected pipe.') }}",
        invalid_binding: "{{ lang._('Check the WAN, rule direction, queue and pipe for each selected rule.') }}",
        shared_pipe: "{{ lang._('Use a dedicated queue and pipe for each direction.') }}",
        route_changed: "{{ lang._('WAN route changed. Verify routes to all reflectors.') }}",
        route_mismatch: "{{ lang._('Check that all reflector routes use the selected WAN.') }}",
        startup_uncertain: "{{ lang._('Startup could not be confirmed.') }}",
        unowned_service: "{{ lang._('Service ownership unknown.') }}",
        recovery_required: "{{ lang._('Static rates could not be verified.') }}",
        unexpected_exit: "{{ lang._('Service exited unexpectedly. Check the system log.') }}",
        missing: "{{ lang._('Waiting for a sample.') }}",
        invalid: "{{ lang._('Invalid sample. Check the system log.') }}",
        stale: "{{ lang._('Sample expired. Waiting for fresh data.') }}",
        heartbeat_gap: "{{ lang._('Delayed sample. Check controller health.') }}",
        delay_unavailable: "{{ lang._('No recent SQMA delay measurements. Check reflector reachability.') }}"
    };
    const fallback = "{{ lang._('Check service status and the system log before retrying.') }}";
    $('#message').text(Object.hasOwn(messages, reason) ? messages[reason] : [fallback, reason].filter(Boolean).join(' '));
    $('#recovery').toggle(['startup_uncertain', 'unowned_service'].includes(reason));
    $('#rates').toggle(reason === 'recovery_required');
    $('#feedback').toggleClass('alert-success', success).toggleClass('alert-warning', !success).show();
}
</script>
