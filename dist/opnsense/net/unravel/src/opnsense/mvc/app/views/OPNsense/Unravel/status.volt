<script>
$(function () {
    let expiry;
    function expire() {
        $('#health').text("{{ lang._('Status expired') }}");
        $('#recovery').hide();
        $('#rates').hide();
        $('#sample, #directions').empty();
    }
    function refresh() {
        const requested = performance.now();
        ajaxGet('/api/unravel/status/get', {}, function (data, status) {
            clearTimeout(expiry);
            setTimeout(refresh, 2000);
            if (status !== 'success' || data?.version !== 1 || !['monitor', 'control'].includes(data.mode) || (data.snapshot && data.snapshot.mode !== data.mode)) {
                expire();
                $('#health').text("{{ lang._('Status unavailable') }}");
                return;
            }
            const value = v => v ?? '—';
            const sample = data.snapshot ?? {};
            if (data.snapshot) {
                const remaining = 3000 - data.age_ms - (performance.now() - requested);
                if (remaining <= 0) {
                    expire();
                    return;
                }
                expiry = setTimeout(expire, remaining);
            }
            $('#health').text([data.mode, data.service, data.health, data.reason].join(' · '));
            $('#recovery').toggle(['startup_uncertain', 'unowned_service'].includes(data.reason));
            $('#rates').toggle(data.reason === 'recovery_required');
            $('#sample').text([data.snapshot_state, value(data.age_ms) + ' ms',
                value(sample.reflectors_healthy) + '/' + value(sample.reflectors_total),
                sample.reason, sample.last_error].filter(Boolean).join(' · '));
            $('#directions').empty();
            for (const dir of ['download', 'upload']) {
                const b = data.bindings?.[dir] ?? {};
                const s = sample[dir] ?? {};
                const row = $('<tr>').appendTo('#directions');
                for (const v of [dir, b.queue, b.pipe, b.expected, b.scheduler, s.observed_kbps,
                                 s.proposed_kbps, s.commanded_kbps, s.verified_kbps, s.excess_delay_ms]) {
                    $('<td>').text(value(v)).appendTo(row);
                }
            }
        });
    }
    refresh();
});
</script>
<div class="content-box">
    <div class="content-box-main">
        <p><strong>{{ lang._('unRAVEL') }}</strong> · <span id="health" role="status"></span></p>
        <p id="recovery" style="display:none">{{ lang._('If startup failed, use Stop on the Service page. If refused, have an administrator verify service ownership before using') }} <code>service unravel onestop</code>. {{ lang._('Then retry Stop.') }}</p>
        <p id="rates" style="display:none">{{ lang._("Static rates need verification. Confirm the controller has exited. If rates are reduced, reapply the static shaper. Use Stop to verify both rates before restarting.") }}</p>
        <p>{{ lang._('Sample, age and healthy reflectors') }} · <span id="sample"></span></p>
        <table class="table table-condensed">
            <thead><tr>
                <th>{{ lang._('Direction') }}</th><th>{{ lang._('Queue') }}</th><th>{{ lang._('Pipe') }}</th>
                <th>{{ lang._('Expected scheduler') }}</th><th>{{ lang._('Live scheduler') }}</th>
                <th>{{ lang._('Observed (kbit/s)') }}</th><th>{{ lang._('Proposed (kbit/s)') }}</th>
                <th>{{ lang._('Last command (kbit/s)') }}</th>
                <th>{{ lang._('Last successful readback (kbit/s)') }}</th><th>{{ lang._('Excess delay (ms)') }}</th>
            </tr></thead>
            <tbody id="directions"></tbody>
        </table>
        <p>{{ lang._('Queue, pipe and expected scheduler reflect the configuration checked at startup. The live scheduler is unknown. Validate checks the queue, its mask and weight, and the scheduler type. Live scheduler parameters remain unknown.') }}</p>
        <p>{{ lang._('In monitor mode proposals are simulations. Observed traffic includes WAN traffic the shaper may drop. Readback shows the last successful check. The current rate may differ.') }}</p>
        <p>{{ lang._('Suspended means readings are hidden. If the service still shows running, stop it on the Service page to end rate control and probes.') }}</p>
    </div>
</div>
