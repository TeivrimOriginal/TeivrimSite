// Page controller for frontend/page.html: one collected page — its title,
// description, headings, text, links and images, read from
// GET /api/pages/{id}. The list lives in pages.js; this screen is the reader
// for one row of it and never talks to the collector directly.

(function () {
    'use strict';

    const { I18n, Theme, Api, $, el } = App;

    // ---------------------------------------------------------------- state

    let pageId = '';
    let data = null;

    // -------------------------------------------------------------- helpers

    function safeDecode(value) {
        try {
            return decodeURIComponent(value);
        } catch (e) {
            return value;
        }
    }

    function readId() {
        const fromPath = String(location.pathname || '').match(/\/page\/([^/]+)\/?$/);
        if (fromPath) return safeDecode(fromPath[1]);
        const fromQuery = new URLSearchParams(location.search || '').get('id');
        return fromQuery || '';
    }

    // Only http(s) URLs become clickable anchors. The record is content
    // collected from a third-party page; a `javascript:` href in it would turn
    // the reader into a vector, and the API is not a guarantee about the row.
    function safeHref(url) {
        if (!url) return null;
        const text = String(url).trim();
        return /^https?:\/\//i.test(text) ? text : null;
    }

    function fmtDate(ts) {
        if (!ts) return '';
        const d = new Date(ts * 1000);
        const lang = I18n.lang === 'ru' ? 'ru-RU' : 'en-US';
        return d.toLocaleDateString(lang, { year: 'numeric', month: '2-digit', day: '2-digit' });
    }

    // ------------------------------------------------------------ rendering

    function metaItem(label, value) {
        if (value === null || value === undefined || value === '') return null;
        return el('span', { class: 'pageview__meta-item' }, [
            el('span', { class: 'pageview__meta-label', text: label }),
            ' ',
            el('span', { class: 'pageview__meta-value', text: String(value) }),
        ]);
    }

    function section(title, body) {
        return el('section', { class: 'pageview__section' }, [
            el('h2', { class: 'pageview__section-title', text: title }),
            body,
        ]);
    }

    function renderState(title, hint, action) {
        const root = $('#page-root');
        root.innerHTML = '';
        const state = el('div', { class: 'state state--error' }, [
            el('div', { class: 'state__title', text: title }),
            el('div', { class: 'state__hint', text: hint }),
            action,
        ]);
        root.appendChild(state);
    }

    function renderNotFound() {
        data = null;
        document.title = I18n.t('page_not_found');
        renderState(
            I18n.t('page_not_found'),
            I18n.t('page_not_found_hint'),
            el('a', { class: 'btn btn--primary', href: '/pages.html', text: I18n.t('back') }),
        );
    }

    function renderError() {
        data = null;
        document.title = I18n.t('page_load_error');
        const retry = el('button', { class: 'btn btn--primary', type: 'button', text: I18n.t('retry') });
        retry.addEventListener('click', () => load());
        renderState(I18n.t('page_load_error'), I18n.t('error_hint'), retry);
    }

    function paint() {
        const root = $('#page-root');
        root.innerHTML = '';

        const title = data.title || data.url || '';
        document.title = title || I18n.t('page_view_title');
        const head = $('#head-title');
        head.textContent = title || I18n.t('page_view_title');

        root.appendChild(el('header', { class: 'pageview__head' }, [
            el('h1', { class: 'pageview__title', text: title }),
            data.description ? el('p', { class: 'pageview__desc', text: data.description }) : null,
            el('div', { class: 'pageview__meta' }, [
                metaItem(I18n.t('page_host'), data.host),
                metaItem(I18n.t('page_lang'), data.lang),
                metaItem(I18n.t('page_depth_label'), data.depth),
                metaItem(I18n.t('page_fetched_at'), fmtDate(data.fetched_at)),
                metaItem(I18n.t('page_status_code'), data.status_code),
            ]),
        ]));

        const source = safeHref(data.url);
        if (source) {
            root.appendChild(el('a', {
                class: 'btn btn--ghost pageview__original',
                href: source,
                target: '_blank',
                rel: 'noopener noreferrer',
                text: I18n.t('page_open_source'),
            }));
        }

        if (data.error) {
            root.appendChild(el('div', { class: 'pageview__error', text: data.error }));
        }

        const headings = (data.headings || []).filter((h) => h && String(h).trim());
        if (headings.length) {
            const list = el('ul', { class: 'pageview__list pageview__headings' });
            for (const heading of headings) {
                list.appendChild(el('li', { class: 'pageview__heading', text: heading }));
            }
            root.appendChild(section(I18n.t('page_headings'), list));
        }

        const paragraphs = String(data.text || '')
            .split(/\n+/)
            .map((s) => s.trim())
            .filter(Boolean);
        const textBody = paragraphs.length
            ? el('div', { class: 'pageview__text' }, paragraphs.map((p) => el('p', { class: 'pageview__para', text: p })))
            : el('p', { class: 'pageview__empty', text: I18n.t('page_no_text') });
        root.appendChild(section(I18n.t('page_text'), textBody));

        const links = (data.links || []).filter((link) => link && safeHref(link.url));
        if (links.length) {
            const list = el('ul', { class: 'pageview__list pageview__links' });
            for (const link of links) {
                const text = (link.text && String(link.text).trim()) || link.url;
                list.appendChild(el('li', { class: 'pageview__item' }, [
                    el('a', {
                        class: 'pageview__link',
                        href: safeHref(link.url),
                        target: '_blank',
                        rel: 'noopener noreferrer',
                        text,
                    }),
                ]));
            }
            root.appendChild(section(I18n.t('page_links'), list));
        }

        const images = (data.images || []).filter((url) => safeHref(url));
        if (images.length) {
            // Not proxied: the image proxy allow-list covers the catalogue's
            // CDNs only, and these URLs come from arbitrary collected pages.
            const list = el('ul', { class: 'pageview__list pageview__images' });
            for (const url of images) {
                list.appendChild(el('li', { class: 'pageview__item' }, [
                    el('a', {
                        class: 'pageview__link pageview__img',
                        href: safeHref(url),
                        target: '_blank',
                        rel: 'noopener noreferrer',
                        text: url,
                    }),
                ]));
            }
            root.appendChild(section(I18n.t('page_images'), list));
        }
    }

    // ---------------------------------------------------------------- data

    async function load() {
        if (!pageId) {
            renderNotFound();
            return;
        }
        try {
            data = await Api.get('/api/pages/' + encodeURIComponent(pageId));
        } catch (e) {
            if (e && e.status === 404) renderNotFound();
            else renderError();
            return;
        }
        paint();
    }

    // ----------------------------------------------------------------- init

    async function init() {
        Theme.apply();
        I18n.setLang(I18n.lang);
        I18n.applyStatic(document);

        $('#btn-theme').addEventListener('click', () => Theme.toggle());
        document.addEventListener('langchange', () => {
            I18n.applyStatic(document);
            if (data) paint();
        });

        pageId = readId();
        await load();
    }

    init();
})();
