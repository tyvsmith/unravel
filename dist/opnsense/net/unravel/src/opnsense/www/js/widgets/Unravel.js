// SPDX-License-Identifier: BSD-2-Clause

const directions = ['download', 'upload'];
const maxAge = 3000;

export default class Unravel extends BaseWidget {
    constructor(config) {
        super(config);
        this.tickTimeout = 2;
        this.timeoutPeriod = 2000;
        this.retryLimit = 0;
    }

    getGridOptions() {
        return {minW: 3, sizeToContent: 350};
    }

    getMarkup() {
        return $('<div>').attr('id', `unravel-${this.id}`).css('padding', '0 8px 8px').append(
            $('<div class="text-center">'),
            $('<table class="table table-condensed">').css('margin', '8px 0')
        );
    }

    onMarkupRendered() {
        this.root = $(document.getElementById(`unravel-${this.id}`));
        this.hideCurrent(this.translations.unavailable);
    }

    hideCurrent(message) {
        clearTimeout(this.expiry);
        this.deadline = null;
        this.root.children().first().text(message);
        this.root.find('table').empty().hide();
    }

    onVisibilityChanged(visible) {
        if (!visible && this.root) {
            this.request = null;
            this.hideCurrent(this.translations.unavailable);
        }
    }

    onWidgetClose() {
        this.onVisibilityChanged(false);
        super.onWidgetClose();
    }

    async onWidgetTick() {
        if (document.hidden) {
            return;
        }
        const start = performance.now();
        const wallStart = Date.now();
        if (this.deadline && wallStart >= this.deadline) {
            this.hideCurrent(this.translations.stale);
        }
        const request = this.ajaxCall('/api/unravel/status/get');
        this.request = request;
        const status = await request.catch(() => null);
        if (this.request !== request || document.hidden) {
            return;
        }
        this.request = null;
        // The monotonic clock can pause in sleep. Compare each browser clock only to itself.
        const elapsed = Math.ceil(Math.max(performance.now() - start, Date.now() - wallStart));
        this.render(status, elapsed);
        // Dashboard schedules the next tick after the request completes.
        this.tickTimeout = Math.max(1, 2 - (performance.now() - start) / 1000);
    }

    /**
     * @param {Record<string, any>|null} status Validated status projection from configd.
     * @param {number} elapsed Request duration in milliseconds, included in sample age.
     */
    render(status, elapsed) {
        const t = this.translations;
        if (status?.version !== 1 || !['monitor', 'control'].includes(status.mode)) {
            return this.hideCurrent(t.unavailable);
        }
        const reason = status.reason === 'ok' ? null : t[`reason_${status.reason}`] ?? status.reason;
        const healthy = status.mode === 'control' ? 'controlling' : 'monitoring';
        if (!status.enabled || status.service !== 'running' || status.health !== healthy ||
            status.snapshot_state !== 'fresh') {
            return this.hideCurrent([t[status.health] ?? t.unknown, reason].filter(Boolean).join(' · '));
        }
        const s = status.snapshot;
        if (s?.mode !== status.mode || !Number.isFinite(status.age_ms) || status.age_ms < 0) {
            return this.hideCurrent(t.invalid);
        }
        const age = status.age_ms + elapsed;
        if (age >= maxAge) {
            return this.hideCurrent(t.stale);
        }

        clearTimeout(this.expiry);
        this.deadline = Date.now() + maxAge - age;
        this.expiry = setTimeout(() => this.hideCurrent(t.stale), maxAge - age);
        const summary = [t[healthy], reason, `${t.age} ${age} ms`];
        if (s.reflectors_healthy != null) {
            summary.push(`${t.reflectors} ${s.reflectors_healthy}/${s.reflectors_total}`);
        }
        this.root.children().show().first().text(summary.filter(Boolean).join(' · '));
        const table = this.root.find('table').empty();
        const active = directions.filter(dir => s[dir] != null);
        const header = $('<tr>').append('<th></th>').appendTo(table);
        active.forEach(dir => header.append($('<th scope="col" class="text-center">').text(t[dir])));
        for (const [label, field, unit] of [
            [t.observed, 'observed_kbps', 'kbit/s'],
            [t.proposed, 'proposed_kbps', 'kbit/s'],
            [t.commanded, 'commanded_kbps', 'kbit/s'],
            [t.verified, 'verified_kbps', 'kbit/s'],
            [t.delay, 'excess_delay_ms', 'ms']
        ]) {
            if (status.mode === 'monitor' && ['commanded_kbps', 'verified_kbps'].includes(field)) {
                continue;
            }
            const row = $('<tr>').append($('<th scope="row">').text(label)).appendTo(table);
            for (const dir of active) {
                const value = s[dir][field];
                row.append($('<td>').text(Number.isFinite(value) ? `${value.toLocaleString()} ${unit}` : t.unavailable));
            }
        }
    }
}
