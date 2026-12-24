<script>
$(function () {
    const save = $('#save');
    const result = $('#result');
    mapDataToFormUI({'frmSettings': '/api/unravel/settings/get'}).done(function (forms) {
        $('.selectpicker').selectpicker('refresh');
        if (forms.frmSettings) {
            save.prop('disabled', false);
        } else {
            result.addClass('text-danger').text("{{ lang._('Could not load settings. Reload the page.') }}");
        }
    });
    $('#frmSettings').on('change input', function () {
        result.empty();
    });
    save.on('click', function () {
        save.prop('disabled', true).find('i').addClass('fa fa-spinner fa-pulse');
        result.empty();
        function complete(data) {
            save.prop('disabled', false).find('i').removeClass('fa fa-spinner fa-pulse');
            const saved = data?.result === 'saved';
            result.toggleClass('text-danger', !saved).text(saved
                ? "{{ lang._('Saved. Apply changes on the Service page.') }}"
                : "{{ lang._('Settings could not be saved. Check the form and try again.') }}");
        }
        saveFormToEndpoint('/api/unravel/settings/set', 'frmSettings', complete, false, complete);
    });
});
</script>
<div class="content-box">
    {{ partial("layout_partials/base_form", ['fields': settings, 'id': 'frmSettings']) }}
</div>
<section class="grid-bottom-reserve __mt">
    <div class="alert content-box">
        <button id="save" type="button" class="btn btn-primary __mr" disabled>
            <b>{{ lang._('Save') }}</b> <i aria-hidden="true"></i>
        </button>
        <span id="result" role="status"></span>
    </div>
</section>
