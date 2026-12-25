{{ partial("OPNsense/Unravel/feedback") }}
<script>
$(function () {
    const labels = {
        running: "{{ lang._('Running') }}",
        stopped: "{{ lang._('Stopped') }}",
        disabled: "{{ lang._('Disabled') }}",
        monitoring: "{{ lang._('Monitoring') }}",
        controlling: "{{ lang._('Controlling') }}",
        degraded: "{{ lang._('Degraded') }}",
        suspended: "{{ lang._('Suspended') }}",
        unknown: "{{ lang._('Unknown') }}",
        monitor: "{{ lang._('Monitor') }}",
        control: "{{ lang._('Rate control') }}",
        cake: 'CAKE',
        fq_codel: 'FQ-CoDel'
    };
    const number = new Intl.NumberFormat(undefined, {maximumFractionDigits: 2});
    const format = (value, unit) => Number.isFinite(value) ? number.format(value) + ' ' + unit : '—';
    const rate = value => Number.isFinite(value) ? format(value / 1000, 'Mbit/s') : '—';
    let expiry;

    function expire(reason) {
        $('#panels .sample, #simulation, #state').hide();
        $('#directions td').text('—');
        showFeedback(reason);
    }

    function refresh() {
        const requested = performance.now();
        const wall = Date.now();
        ajaxGet('/api/unravel/status/get', {}, function (data, status) {
            clearTimeout(expiry);
            setTimeout(refresh, 1000);
            if (status !== 'success' || data?.version !== 1 || !['monitor', 'control'].includes(data.mode)) {
                $('#service, #mode').text(labels.unknown);
                $('#suspended').hide();
                return expire('backend_unavailable');
            }
            let sample = data.snapshot;
            let problem;
            if (sample) {
                const age = data.age_ms + Math.ceil(Math.max(performance.now() - requested, Date.now() - wall));
                if (sample.mode !== data.mode || data.snapshot_state !== 'fresh' ||
                    !Number.isFinite(data.age_ms) || data.age_ms < 0) {
                    problem = 'invalid';
                } else if (age >= 3000) {
                    problem = 'stale';
                } else {
                    expiry = setTimeout(() => expire('stale'), 3000 - age);
                    $('#age').text(format(age, 'ms'));
                    $('#reflectors').text(sample.reflectors_total ?? '—');
                }
                if (problem) sample = null;
            }
            $('#panels').show();
            $('#service').text(labels[data.service] ?? labels.unknown);
            $('#mode').text(data.enabled === false && data.service === 'stopped' ? '—' : labels[data.mode]);
            $('#state').show();
            $('#health').text(labels[data.health] ?? labels.unknown);
            $('#state').toggleClass('label-success', ['monitoring', 'controlling'].includes(data.health))
                .toggleClass('label-warning', ['degraded', 'suspended', 'unknown'].includes(data.health))
                .toggleClass('label-default', ['disabled', 'stopped'].includes(data.health));
            $('#suspended').toggle(data.health === 'suspended' && data.service === 'running');
            $('#panels .sample').toggle(Boolean(sample));
            if (['ok', 'service_stopped', 'disabled'].includes(data.reason)) {
                $('#feedback').hide();
            } else {
                showFeedback(data.reason);
            }
            const control = data.mode === 'control';
            $('#activity .control').toggle(control);
            $('#simulation').toggle(!control && Boolean(sample));
            const rows = $('#directions').empty();
            const bindings = $('#bindings').empty();
            for (const dir of ['download', 'upload']) {
                const link = data.bindings?.[dir];
                if (!link) continue;
                const name = dir === 'download' ? "{{ lang._('Download') }}" : "{{ lang._('Upload') }}";
                const row = $('<tr>').append($('<th scope="row">').text(name));
                row.clone().appendTo(bindings).append(
                    $('<td>').text(link.queue), $('<td>').text(link.pipe),
                    $('<td>').text(labels[link.expected] ?? labels.unknown));
                const values = sample?.[dir];
                const cells = [rate(values?.observed_kbps), rate(values?.proposed_kbps)];
                if (control) cells.push(rate(values?.commanded_kbps), rate(values?.verified_kbps));
                cells.push(format(values?.excess_delay_ms, 'ms'));
                for (const value of cells) row.append($('<td class="text-right">').text(value));
                rows.append(row);
            }
            $('#traffic, #bindingDetails').toggle(bindings.children().length > 0);
            if (problem) expire(problem);
        });
    }
    refresh();
});
</script>
<div id="suspended" class="alert alert-warning" style="display:none">
    {{ lang._('The service is still running. Use Stop on the Service page to end rate control and probes.') }}
</div>
<div id="panels" style="display:none">
    <ul class="nav nav-tabs" data-tabs="tabs" id="maintabs">
        <li class="active"><a data-toggle="tab" href="#activity">{{ lang._('Current Activity') }}</a></li>
        <li><a data-toggle="tab" href="#details">{{ lang._('Details') }}</a></li>
    </ul>
    <div class="tab-content">
        <div id="activity" class="tab-pane fade in active content-box">
            <div id="summary" class="alert __nomb">
                <span id="state" class="label label-opnsense __mr"><span id="health"></span></span>
                <span class="sample pull-right">{{ lang._('Sample age') }} <span id="age"></span></span>
                <span id="simulation">{{ lang._('Proposed limits are simulated. Shaper rates stay unchanged.') }}</span>
            </div>
            <div class="table-responsive" id="traffic">
                <table class="table table-condensed table-hover">
                    <thead><tr>
                        <th>{{ lang._('Direction') }}</th>
                        <th class="text-right">{{ lang._('WAN traffic') }}</th>
                        <th class="text-right">{{ lang._('Proposed limit') }}</th>
                        <th class="text-right control">{{ lang._('Last command') }}</th>
                        <th class="text-right control">{{ lang._('Last readback') }}</th>
                        <th class="text-right">{{ lang._('Excess delay') }}</th>
                    </tr></thead>
                    <tbody id="directions"></tbody>
                </table>
            </div>
        </div>
        <div id="details" class="tab-pane fade">
            <div class="content-box">
                <table class="table table-striped table-condensed">
                    <thead><tr><th>{{ lang._('Name') }}</th><th>{{ lang._('Value') }}</th></tr></thead>
                    <tbody>
                        <tr><td>{{ lang._('Service') }}</td><td id="service"></td></tr>
                        <tr><td>{{ lang._('Mode') }}</td><td id="mode"></td></tr>
                        <tr class="sample"><td>{{ lang._('Assigned reflectors') }}</td><td><span id="reflectors"></span></td></tr>
                    </tbody>
                </table>
            </div>
            <div id="bindingDetails" class="content-box __mt table-responsive">
                <table class="table table-condensed">
                    <thead><tr>
                        <th>{{ lang._('Direction') }}</th><th>{{ lang._('Queue') }}</th>
                        <th>{{ lang._('Pipe') }}</th><th>{{ lang._('Expected scheduler') }}</th>
                    </tr></thead>
                    <tbody id="bindings"></tbody>
                    <tfoot><tr><td colspan="4">{{ lang._('Bindings reflect startup checks. Use Validate for live checks. WAN traffic includes packets the shaper may drop. The last readback may differ from the current rate.') }}</td></tr></tfoot>
                </table>
            </div>
        </div>
    </div>
</div>
