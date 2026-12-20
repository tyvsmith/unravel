<script>
$(function () {
    mapDataToFormUI({'frmSettings': '/api/unravel/settings/get'}).done(function (forms) {
        $('.selectpicker').selectpicker('refresh');
        $('#save').prop('disabled', !forms.frmSettings);
    });
    $('#save').on('click', function () {
        $('#result').empty();
        saveFormToEndpoint('/api/unravel/settings/set', 'frmSettings', function (data) {
            if (data.result === 'saved') {
                $('#result').text("{{ lang._('Saved. Apply changes on the Service page.') }}");
            }
        });
    });
});
</script>
<div class="content-box">
    {{ partial("layout_partials/base_form", ['fields': settings, 'id': 'frmSettings']) }}
    <div class="content-box-main">
        <button id="save" type="button" class="btn btn-primary" disabled>{{ lang._('Save') }}</button>
        <span id="result" role="status"></span>
    </div>
</div>
