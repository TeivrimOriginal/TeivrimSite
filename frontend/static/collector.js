// Operator console for the page collector: frontend/static/collector.js.
//
// Reads GET /api/pages/status and draws the counters, the running flag and the
// queue; posts to /api/pages/collect and /api/pages/abort with the admin token
// the operator types into the form. The token is never stored — it lives in the
// input field for the duration of the visit.

(function () {
    'use strict';

    const { I18n, Theme, Api, $, el } = App;

    // ------------------------------------------------------------- helpers

    function fmtDate(ts) {
        if (!ts) return '';
        const d = new Date(ts * 1000);
        const lang = I18n.lang === 'ru' ? 'ru-RU' : 'en-US';
        return d.toLocaleDateString(lang, { year: 'numeric', month: '2-digit', day: '2-digit' });
    }

    function renderMessage(message, isError) {
        const box = $('#collector-result');
        if (!message) {
            box.hidden = true;
            box.textContent = '';
            return;
        }
        box.hidden = false;
        box.className = 'collector__result' + (isError ? ' is-error' : '');
        box.textContent = message;
    }

    function renderStatus(message, isError) {
        const box = $('#collector-status');
        if (!message) {
            box.hidden = true;
            box.textContent = '';
            return;
        }
        box.hidden = false;
        box.className = 'collector__status' + (isError ? ' is-error' : '');
        box.textContent = message;
    }

    function statItem(label, value) {
        return el('div', { class: 'collector__stat' }, [
            el('span', { class: 'collector__stat-label', text: label }),
            el('span', { class: 'collector__stat-value', text: String(value) }),
        ]);
    }

    function token() {
        return String($('#collector-token').value || '').trim();
    }

    function urls() {
        return String($('#collector-urls').value || '')
            .split(/\n/)
            .map((s) => s.trim())
            .filter(Boolean);
    }

    // ----------------------------------------------------------- rendering

    function paintStats(payload) {
        const s = payload.stats || {};
        const box = $('#collector-stats');
        box.innerHTML = '';
        box.appendChild(statItem(I18n.t('collector_pages'), s.pages || 0));
        box.appendChild(statItem(I18n.t('collector_hosts'), s.hosts || 0));
        box.appendChild(statItem(I18n.t('collector_queued'), s.queued || 0));
        box.appendChild(statItem(I18n.t('collector_in_flight'), s.in_flight || 0));
        box.appendChild(statItem(I18n.t('collector_failed'), s.failed || 0));
        box.appendChild(statItem(I18n.t('collector_last_fetched'), s.last_fetched_at ? fmtDate(s.last_fetched_at) : '—'));
    }

    function paintQueue(rows) {
        const box = $('#collector-queue');
        box.innerHTML = '';
        if (!rows || rows.length === 0) {
            box.appendChild(el('p', { class: 'collector__empty', text: I18n.t('collector_queue_empty') }));
            return;
        }
        for (const row of rows) {
            box.appendChild(el('div', { class: 'collector__queue-row' }, [
                el('span', { class: 'collector__queue-url', text: row.url }),
                el('span', { class: 'collector__queue-meta', text: I18n.t('collector_queue_depth') + ': ' + row.depth }),
                el('span', { class: 'collector__queue-meta', text: I18n.t('collector_queue_attempts') + ': ' + row.attempts }),
                row.last_error ? el('span', { class: 'collector__queue-error', text: row.last_error }) : null,
            ]));
        }
    }

    function paintRunning(running) {
        const node = $('#collector-running');
        node.textContent = running ? I18n.t('collector_running') : I18n.t('collector_idle');
        node.className = 'collector__running' + (running ? ' is-running' : '');
    }

    // ---------------------------------------------------------------- data

    async function load() {
        renderStatus(I18n.t('loading'), false);
        let payload;
        try {
            payload = await Api.get('/api/pages/status');
        } catch (e) {
            renderStatus(I18n.t('collector_error'), true);
            return;
        }
        renderStatus('', false);
        paintRunning(!!(payload && payload.running));
        if (payload) {
            paintStats(payload);
            paintQueue(payload.queue);
        }
    }

    async function submit() {
        renderMessage('', false);
        const admin = token();
        if (!admin) {
            renderMessage(I18n.t('collector_token_required'), true);
            return;
        }
        const list = urls();
        if (list.length === 0) {
            renderMessage(I18n.t('collector_urls_required'), true);
            return;
        }
        let result;
        try {
            result = await Api.request('/api/pages/collect', {
                method: 'POST',
                headers: { 'X-Admin-Token': admin },
                body: { urls: list },
            });
        } catch (e) {
            renderMessage(I18n.t('collector_action_error') + ': ' + ((e && e.message) || ''), true);
            return;
        }
        renderMessage(I18n.t('collector_queued_ok') + ': ' + ((result && result.queued) || 0), false);
        await load();
    }

    async function abort() {
        renderMessage('', false);
        const admin = token();
        if (!admin) {
            renderMessage(I18n.t('collector_token_required'), true);
            return;
        }
        try {
            await Api.request('/api/pages/abort', {
                method: 'POST',
                headers: { 'X-Admin-Token': admin },
                body: {},
            });
        } catch (e) {
            renderMessage(I18n.t('collector_action_error') + ': ' + ((e && e.message) || ''), true);
            return;
        }
        renderMessage(I18n.t('collector_aborted_ok'), false);
        await load();
    }

    // -------------------------------------------------------------- binds

    function bind() {
        $('#btn-theme').addEventListener('click', () => Theme.toggle());
        $('#collector-refresh').addEventListener('click', () => load());
        $('#collector-submit').addEventListener('click', () => submit());
        $('#collector-abort').addEventListener('click', () => abort());
        document.addEventListener('langchange', () => {
            I18n.applyStatic(document);
            load();
        });
    }

    async function init() {
        Theme.apply();
        I18n.setLang(I18n.lang);
        I18n.applyStatic(document);
        bind();
        await load();
    }

    init();
})();
