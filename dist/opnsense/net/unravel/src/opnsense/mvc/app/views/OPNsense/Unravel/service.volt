<script>
$(function () {
    $('#actions button').on('click', function () {
        $('#actions button').prop('disabled', true);
        $('#result').empty();
        $('#recovery, #rates, #config, #package').hide();
        ajaxCall('/api/unravel/service/' + this.id, {}, function (data, status) {
            $('#actions button').prop('disabled', false);
            $('#package').toggle(data?.reason === 'package_mismatch');
            $('#config').toggle(data?.reason === 'control_config_rejected');
            $('#rates').toggle(data?.reason === 'recovery_required');
            $('#recovery').toggle(['startup_uncertain', 'unowned_service'].includes(data?.reason));
            $('#result').text(status === 'success' ? data.status + ' · ' + data.reason
                : "{{ lang._('Request failed. Check controller status before retrying.') }}");
        });
    });
});
</script>
<div id="actions" class="content-box">
    <div class="content-box-main">
        <p class="alert alert-warning">{{ lang._('Do not run Validate, Start or Apply during any reload or teardown. Wait for the action to finish before reloading or removing services. These checks cannot prevent concurrent changes to dummynet.') }}</p>
        <p>{{ lang._('Validate checks saved settings and live bindings. Apply starts or restarts an enabled controller and stops a disabled one. Start requires the controller to be stopped.') }}</p>
        <p>{{ lang._('Start sends probes. Monitor mode leaves rates unchanged. Experimental rate control requires a compatible daemon and exclusive use of both pipes. Stop rate control before a planned shaper reload or os-cake Apply. Control can resume when the original WAN returns or after a verified crash recovery. Stop cancels a pending restart.') }}</p>
        <button id="validate" type="button" class="btn btn-default">{{ lang._('Validate') }}</button>
        <button id="reconfigure" type="button" class="btn btn-primary">{{ lang._('Apply') }}</button>
        <button id="start" type="button" class="btn btn-default">{{ lang._('Start') }}</button>
        <button id="stop" type="button" class="btn btn-default">{{ lang._('Stop') }}</button>
        <span id="result" role="status"></span>
        <p id="package" style="display:none">{{ lang._('Install the matching unRAVEL daemon version and package variant before starting.') }}</p>
        <p id="config" style="display:none">{{ lang._('The daemon rejected rate control. Check the configured limits and whether this build supports control. Uncheck Control CAKE rates for monitor mode.') }}</p>
        <p id="rates" style="display:none">{{ lang._('Confirm the controller has exited. Check both static rates and reapply the static shaper if needed. Then retry Stop.') }}</p>
        <p id="recovery" style="display:none">{{ lang._('If startup failed, select Stop. If refused, have an administrator verify service ownership before using') }} <code>service unravel onestop</code>. {{ lang._('After the process and its pidfile are gone, select Stop again to finish recovery.') }}</p>
    </div>
</div>
