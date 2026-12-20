// SPDX-License-Identifier: BSD-2-Clause

const directions = ['download', 'upload'];
const maxAge = 3000;
const historyWindow = 15 * 60 * 1000;
const integer = value => Number.isSafeInteger(value) && value >= 0;
const token = value => typeof value === 'string' && /^[a-z][a-z0-9_]{0,63}$/.test(value);
const metric = value => Number.isFinite(value) && Math.abs(value) <= Number.MAX_SAFE_INTEGER;
const rate = value => value === null || (metric(value) && value >= 0);

const limit = value => value === null || (integer(value) && value >= 1 && value <= 4294967);

function validDirection(binding, sample) {
    if (binding === null || sample === null) {
        return binding === null && sample === null;
    }
    return integer(binding?.pipe) && binding.pipe > 0 && integer(binding.queue) && binding.queue > 0 &&
        ['fq_codel', 'cake'].includes(binding.expected) &&
        (binding.scheduler === null || binding.scheduler === binding.expected) &&
        rate(sample?.observed_kbps) && rate(sample.proposed_kbps) &&
        (sample.excess_delay_ms === null || metric(sample.excess_delay_ms)) &&
        limit(sample.commanded_kbps) && limit(sample.verified_kbps);
}

function validSnapshot({mode, bindings, snapshot: s, age_ms}) {
    return s?.version === 1 && s.mode === mode && s.instance === 'unravel' &&
        integer(s.seq) && integer(s.timestamp_ms) && Number.isFinite(new Date(s.timestamp_ms).getTime()) &&
        integer(s.sample_age_ms) && integer(age_ms) && age_ms >= s.sample_age_ms &&
        (s.reflectors_healthy === null || integer(s.reflectors_healthy)) &&
        (s.reflectors_total === null || integer(s.reflectors_total)) &&
        (s.reflectors_healthy === null || s.reflectors_total === null || s.reflectors_healthy <= s.reflectors_total) &&
        (s.reason === null || token(s.reason)) && (s.last_error === null || token(s.last_error)) &&
        (s.download !== null || s.upload !== null) &&
        directions.every(dir => validDirection(bindings?.[dir], s[dir]));
}

export default class Unravel extends BaseWidget {
    constructor(config) {
        super(config);
        this.tickTimeout = 1;
        this.timeoutPeriod = 2000;
        this.retryLimit = 0;
        this.chart = null;
    }

    getGridOptions() {
        return {minW: 3, sizeToContent: 650};
    }

    getMarkup() {
        return $('<div>').attr('id', `unravel-${this.id}`).css('padding', '0 8px 8px').append(
            $('<div class="text-center">'),
            $('<table class="table table-condensed">').css('margin', '8px 0'),
            $('<small>').text(this.translations.history),
            $('<div class="canvas-container-noaspectratio" style="height: 180px"><canvas></canvas></div>')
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
        if (this.previous) {
            // Wait for the next distinct timestamp to place one gap between samples.
            this.previous.gap = true;
            this.ageHistory();
        } else {
            this.root.children().slice(2).hide();
        }
    }

    ageHistory() {
        const elapsed = Math.max(0, Date.now() - this.previous.received);
        if (elapsed >= historyWindow) {
            this.resetHistory();
            this.root.children().slice(2).hide();
        } else if (this.trimHistory(this.previous.x + elapsed)) {
            this.chart.update('none');
        }
    }

    resetHistory() {
        this.chart?.destroy();
        this.chart = null;
        this.previous = null;
    }

    onVisibilityChanged(visible) {
        if (!visible && this.root) {
            this.request = null;
            this.hideCurrent(this.translations.unavailable);
        } else if (visible && this.previous?.gap) {
            this.ageHistory();
        }
    }

    onWidgetClose() {
        this.onVisibilityChanged(false);
        this.resetHistory();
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
        this.tickTimeout = Math.max(0.25, 1 - (performance.now() - start) / 1000);
    }

    render(status, elapsed) {
        const t = this.translations;
        if (status?.version !== 1 || !['monitor', 'control'].includes(status.mode) || !token(status.reason) ||
            (typeof status.enabled !== 'boolean' && !(status.enabled === null && ['suspended', 'unknown'].includes(status.health))) ||
            !['running', 'stopped', 'unknown'].includes(status.service) ||
            !['missing', 'invalid', 'stale', 'fresh'].includes(status.snapshot_state) ||
            !['disabled', 'stopped', 'suspended', 'degraded', 'controlling', 'monitoring', 'unknown'].includes(status.health)) {
            return this.hideCurrent(t.unavailable);
        }
        const translate = value => t[`reason_${value}`] ?? value;
        const reason = status.reason === 'ok' ? null : translate(status.reason);
        const healthy = status.mode === 'control' ? 'controlling' : 'monitoring';
        if (!status.enabled || status.service !== 'running' || status.health !== healthy ||
            status.snapshot_state !== 'fresh' || !['ok', 'quorum_unknown'].includes(status.reason)) {
            const summary = [status.health === healthy ? null : t[status.health], reason];
            if (integer(status.age_ms)) {
                summary.push(`${t.age} ${status.age_ms}\u00a0ms`);
            }
            const state = status.snapshot_state === 'fresh' ? null : t[status.snapshot_state];
            if (state !== reason) {
                summary.push(state);
            }
            return this.hideCurrent([...summary, t.unavailable].filter(Boolean).join(' · '));
        }
        if (!validSnapshot(status)) {
            return this.hideCurrent(t.invalid);
        }
        const s = status.snapshot;
        const age = status.age_ms + elapsed;
        if (age > maxAge) {
            return this.hideCurrent(t.stale);
        }

        clearTimeout(this.expiry);
        this.deadline = Date.now() + maxAge - age;
        this.expiry = setTimeout(() => this.hideCurrent(t.stale), maxAge - age);
        const summary = [t[healthy], reason, translate(s.reason), translate(s.last_error), `${t.age} ${age}\u00a0ms`,
            `${t.reflectors} ${s.reflectors_healthy ?? '?'}/${s.reflectors_total ?? '?'}`];
        this.root.children().show().first().text(summary.filter(Boolean).join(' · '));
        const table = this.root.find('table').empty();
        const active = directions.filter(dir => s[dir] !== null);
        const header = $('<tr>').append('<th></th>').appendTo(table);
        active.forEach(dir => header.append($('<th scope="col" class="text-center">').text(t[dir])));
        for (const [label, field, unit] of [
            [t.observed, 'observed_kbps', 'kbit/s'],
            [t.proposed, 'proposed_kbps', 'kbit/s'],
            [t.commanded, 'commanded_kbps', 'kbit/s'],
            [t.verified, 'verified_kbps', 'kbit/s'],
            [t.delay, 'excess_delay_ms', 'ms']
        ]) {
            const row = $('<tr>').append($('<th scope="row">').text(label)).appendTo(table);
            for (const dir of active) {
                const value = s[dir][field];
                row.append($('<td>').text(value === null ? t.unavailable : `${value.toLocaleString()} ${unit}`));
            }
        }
        this.record(status, active);
    }

    record({snapshot: s, bindings}, active) {
        const key = JSON.stringify(active.map(dir => {
            const {pipe, queue, expected, scheduler} = bindings[dir];
            return [s.mode, dir, pipe, queue, expected, scheduler];
        }));
        const previous = this.previous;
        const x = s.timestamp_ms;
        if (previous?.key === key && previous.seq === s.seq && previous.x === x) {
            return;
        }
        if (!previous || previous.key !== key || s.seq <= previous.seq || x <= previous.x) {
            this.resetHistory();
            this.chart = this.createChart(active);
        } else if (previous.gap || x - previous.x > maxAge) {
            // Polling jitter can skip a sequence even when the writer is healthy.
            for (const series of this.chart.data.datasets) {
                series.data.push({x: (previous.x + x) / 2, y: null});
            }
        }
        this.previous = {key, seq: s.seq, x, received: Date.now()};
        for (const {data, dir, field} of this.chart.data.datasets) {
            data.push({x, y: s[dir][field]});
        }
        this.trimHistory(x);
        this.chart.update('none');
    }

    trimHistory(x) {
        const datasets = this.chart.data.datasets;
        const before = datasets[0].data.length;
        for (const {data} of datasets) {
            while (data.length && (data.length > historyWindow / 1000 || data[0].x <= x - historyWindow)) {
                data.shift();
            }
        }
        return datasets[0].data.length !== before;
    }

    createChart(active) {
        const t = this.translations;
        const datasets = active.flatMap(dir => ['observed', 'proposed'].map(kind => ({
            dir,
            field: `${kind}_kbps`,
            label: `${t[dir]} · ${t[kind]}`,
            borderColor: dir === 'download' ? '#2879b8' : '#d94f00',
            borderDash: kind === 'proposed' ? [5, 3] : [],
            borderWidth: 2,
            pointRadius: 0,
            data: []
        })));
        return new Chart(this.root.find('canvas')[0], {
            type: 'line',
            data: {datasets},
            options: {
                animation: false,
                maintainAspectRatio: false,
                parsing: false,
                interaction: {mode: 'index', intersect: false},
                plugins: {
                    colorschemes: false,
                    legend: {labels: {boxWidth: 22, boxHeight: 1}}
                },
                scales: {
                    x: {type: 'time', time: {tooltipFormat: 'HH:mm:ss'}, ticks: {maxTicksLimit: 4}},
                    y: {beginAtZero: true}
                }
            }
        });
    }
}
