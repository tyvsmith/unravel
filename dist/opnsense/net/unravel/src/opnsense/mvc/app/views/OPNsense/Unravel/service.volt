{{ partial("OPNsense/Unravel/feedback") }}
<script>
$(function () {
    $('#actions button').on('click', function () {
        const icon = $(this).find('i');
        const original = icon.attr('class');
        icon.attr('class', 'fa fa-fw fa-spinner fa-pulse');
        $('#actions button').prop('disabled', true);
        $('#feedback').hide();
        ajaxCall('/api/unravel/service/' + this.id, {}, function (data, status) {
            icon.attr('class', original);
            $('#actions button').prop('disabled', false);
            showFeedback(status === 'success' ? data?.reason : null, status === 'success' && data?.status === 'ok');
        });
    });
});
</script>
<div id="actions">
    <div class="tab-content content-box __mb">
        <table class="table table-condensed table-hover table-striped table-responsive">
            <thead><tr>
                <th>{{ lang._('Name') }}</th>
                <th>{{ lang._('Description') }}</th>
                <th class="text-right">{{ lang._('Commands') }}</th>
            </tr></thead>
            <tbody><tr>
                <td>unRAVEL</td>
                <td>{{ lang._('WAN latency monitoring and adaptive shaping') }}</td>
                <td class="text-right text-nowrap">
                    <button type="button" id="start" class="btn btn-xs btn-default" title="{{ lang._('Start') }}" aria-label="{{ lang._('Start') }}"><i class="fa fa-play fa-fw"></i></button>
                    <button type="button" id="stop" class="btn btn-xs btn-default" title="{{ lang._('Stop and cancel automatic restart') }}" aria-label="{{ lang._('Stop and cancel automatic restart') }}"><i class="fa fa-stop fa-fw"></i></button>
                </td>
            </tr></tbody>
        </table>
    </div>
    <section class="grid-bottom-reserve __mt">
        <div class="alert content-box">
            <button id="reconfigure" type="button" class="btn btn-primary __mr"><b>{{ lang._('Apply') }}</b><i class=""></i></button>
            <button id="validate" type="button" class="btn btn-default __mr" title="{{ lang._('Check saved settings, WAN routes and live bindings without starting the service.') }}">{{ lang._('Validate') }}<i class=""></i></button>
            {{ lang._('Apply starts or restarts an enabled service and stops a disabled one.') }}
        </div>
    </section>
</div>
<div class="alert alert-warning">
    <i class="fa fa-exclamation-triangle fa-fw" aria-hidden="true"></i>
    {{ lang._('Stop rate control before a shaper reload or os-cake Apply. Wait for service actions to finish before reloading or removing services.') }}
</div>
