// Page controller for frontend/pages.html. Lists the pages collected by the
// collector: title, host, date, depth. Kept out of catalog.js so the catalogue
// page does not carry a second job, and out of app.js so the shared runtime
// stays language- and page-agnostic.

(function () {
    'use strict';

    const { I18n, Theme, Api, $, esc, el } = App;

    // ---------------------------------------------------------------- state

    let pageState = { q: '', sort: 'recent', page: 1 };
    let total = 0;
    let totalPages = 0;
    let lastRequestSeq = 0;

    const perPage = 24;

    const sortLabels = {
        recent: 'page_recent',
        title: 'page_title',
        url: 'page_url',
        depth: 'page_depth',
    };

    // ------------------------------------------------------------- helpers

    function sortValue() {
        return sortLabels[pageState.sort] ? pageState.sort : 'recent';
    }

    function readUrl() {
        const p = new URLSearchParams(location.search);
        const next = { q: '', sort: 'recent', page: 1 };
        const q = p.get('q');
        if (q !== null && q !== '') next.q = q;
        const s = p.get('sort');
        if (s !== null && sortLabels[s]) next.sort = s;
        const pg = Number(p.get('page') || '1');
        if (Number.isInteger(pg) && pg > 0) next.page = pg;
        pageState = next;
    }

    function writeUrl() {
        const p = new URLSearchParams();
        if (pageState.q) p.set('q', pageState.q);
        if (pageState.sort !== 'recent') p.set('sort', pageState.sort);
        if (pageState.page > 1) p.set('page', String(pageState.page));
        const url = location.pathname + (p.toString() ? '?' + p.toString() : '');
        history.replaceState({}, '', url);
    }

    function fmtDate(ts) {
        if (!ts) return '';
        const d = new Date(ts * 1000);
        const lang = I18n.lang === 'ru' ? 'ru-RU' : 'en-US';
        return d.toLocaleDateString(lang, { year: 'numeric', month: '2-digit', day: '2-digit' });
    }

    // ------------------------------------------------------------ rendering

    function renderStatus(message, isError) {
        const status = $('#pages-status');
        if (!message) { status.hidden = true; status.textContent = ''; return; }
        status.hidden = false;
        status.className = 'pages__status' + (isError ? ' is-error' : '');
        status.textContent = message;
    }

    function renderEmpty(message, hint) {
        const empty = $('#pages-empty');
        empty.hidden = false;
        empty.innerHTML = '';
        const title = el('div', { class: 'pages__empty-title', text: message });
        empty.appendChild(title);
        if (hint) {
            empty.appendChild(el('p', { class: 'pages__empty-hint', text: hint }));
        }
    }

    function renderList(items) {
        const list = $('#pages-list');
        list.innerHTML = '';
        if (!items || items.length === 0) {
            renderEmpty(I18n.t('page_empty'), I18n.t('page_empty_hint'));
            return;
        }
        for (const row of items) {
            const host = row.host || '';
            const title = row.title || row.url || I18n.t('page_empty');
            // The card opens the page's own reader screen rather than the
            // original site; the reader links out to the source.
            const link = row.id !== undefined && row.id !== null
                ? '/page/' + encodeURIComponent(String(row.id))
                : (row.url || '#');
            const node = el('a', { class: 'page', href: link, 'aria-label': title }, [
                el('div', { class: 'page__head' }, [
                    el('h3', { class: 'page__title', text: title }),
                    el('span', { class: 'page__host', text: host }),
                ]),
                el('div', { class: 'page__meta' }, [
                    row.lang ? el('span', { class: 'page__lang', text: row.lang }) : null,
                    row.depth !== undefined && row.depth !== null ? el('span', { class: 'page__depth', text: I18n.t('page_depth_label') + ': ' + row.depth }) : null,
                    row.fetched_at ? el('time', { class: 'page__date', datetime: String(row.fetched_at), text: fmtDate(row.fetched_at) }) : null,
                ]),
            ]);
            list.appendChild(node);
        }
    }

    function renderPager() {
        const pager = $('#pages-pager');
        if (totalPages <= 1) { pager.hidden = true; return; }
        pager.hidden = false;
        $('#pages-prev').disabled = pageState.page <= 1;
        $('#pages-next').disabled = pageState.page >= totalPages;
        $('#pages-page-label').textContent = pageState.page + ' / ' + totalPages;
    }

    // ---------------------------------------------------------------- data

    async function load() {
        const seq = ++lastRequestSeq;
        renderStatus(I18n.t('loading'), false);
        const params = { sort: sortValue(), page: pageState.page, per_page: perPage };
        if (pageState.q) params.q = pageState.q;
        let data;
        try {
            data = await Api.get('/api/pages', params);
        } catch (e) {
            if (seq !== lastRequestSeq) return;
            renderStatus(I18n.t('page_error'), true);
            return;
        }
        if (seq !== lastRequestSeq) return;

        total = data.total || 0;
        totalPages = data.total_pages || 1;
        $('#pages-empty').hidden = true;
        renderStatus('', false);
        if (!data.items || data.items.length === 0) {
            if (total === 0) renderEmpty(I18n.t('page_empty'), I18n.t('page_empty_hint'));
            else renderEmpty(I18n.t('page_empty_result'), '');
            renderPager();
            return;
        }
        renderList(data.items);
        renderPager();
    }

    // -------------------------------------------------------------- binds

    function bind() {
        $('#btn-theme').addEventListener('click', () => Theme.toggle());

        const search = $('#pages-search');
        let debounceTimer = null;
        search.addEventListener('input', () => {
            clearTimeout(debounceTimer);
            debounceTimer = setTimeout(() => {
                pageState.q = search.value.trim();
                pageState.page = 1;
                writeUrl();
                load();
            }, 250);
        });

        $('#pages-sort').addEventListener('change', () => {
            pageState.sort = $('#pages-sort').value;
            pageState.page = 1;
            writeUrl();
            load();
        });

        $('#pages-prev').addEventListener('click', () => {
            if (pageState.page <= 1) return;
            pageState.page -= 1;
            writeUrl();
            load();
        });
        $('#pages-next').addEventListener('click', () => {
            if (pageState.page >= totalPages) return;
            pageState.page += 1;
            writeUrl();
            load();
        });

        window.addEventListener('popstate', () => {
            readUrl();
            $('#pages-search').value = pageState.q;
            $('#pages-sort').value = sortValue();
            load();
        });

        document.addEventListener('langchange', () => {
            I18n.applyStatic(document);
            bindLabels();
            load();
        });
    }

    function bindLabels() {
        $('#pages-sort').value = sortValue();
    }

    async function init() {
        Theme.apply();
        I18n.setLang(I18n.lang);
        I18n.applyStatic(document);
        readUrl();
        $('#pages-search').value = pageState.q;
        $('#pages-sort').value = sortValue();
        bind();
        await load();
    }

    init();
})();
