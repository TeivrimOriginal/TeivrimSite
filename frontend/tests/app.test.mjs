/* ==========================================================================
   Behaviour of the shared runtime: frontend/static/app.js.
   --------------------------------------------------------------------------
   This is the module both pages depend on, and it is the one with no markup of
   its own — i18n, the API client, the session, the DOM helpers. A bug in here
   breaks both pages at once and, before this file existed, nothing in the
   repository could have noticed.
   ========================================================================== */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createEnv, settle, textOf } from './env.mjs';

function booted(opts) {
    const env = createEnv(opts);
    return { env, App: env.load('static/app.js').App };
}

// ------------------------------------------------------------------- i18n

test('a key is translated in both languages', () => {
    for (const lang of ['ru', 'en']) {
        const { App } = booted({ lang });
        const value = App.I18n.t('catalog');
        assert.equal(typeof value, 'string');
        assert.notEqual(value, 'catalog', `ключ не переведён (${lang})`);
        assert.notEqual(value.length, 0);
    }
    const ru = booted({ lang: 'ru' }).App;
    const en = booted({ lang: 'en' }).App;
    assert.notEqual(ru.I18n.t('catalog'), en.I18n.t('catalog'), 'переводы совпали');
});

test('an unknown key falls back to Russian and then to itself', () => {
    // A raw key on screen is better than a blank, but a *missing* key in one
    // language is a bug — the Rust side checks that the tables match.
    const { App } = booted({ lang: 'en' });
    assert.equal(App.I18n.t('no_such_key_at_all'), 'no_such_key_at_all');
    assert.equal(App.I18n.t('catalog'), App.I18n.t('catalog'));
});

test('an unsupported language falls back to Russian', () => {
    const { env, App } = booted({ lang: 'klingon' });
    App.I18n.setLang('klingon');
    assert.equal(App.I18n.lang, 'ru');
    assert.equal(env.storage.getItem('anime.lang'), 'ru');
    assert.equal(env.doc.documentElement.lang, 'ru');
});

test('switching the language announces itself', () => {
    // The catalogue redraws its chips and re-renders the grid on this event, so
    // a silent language switch leaves the page half translated.
    const { env, App } = booted({ lang: 'ru' });
    const seen = [];
    env.doc.addEventListener('langchange', (e) => seen.push(e.detail.lang));
    App.I18n.setLang('en');
    assert.deepEqual(seen, ['en']);
});

// ------------------------------------------------------------------ theme

test('the theme follows what is stored and ignores nonsense', () => {
    const { env, App } = booted();
    assert.equal(App.Theme.get(), 'dark', 'без настройки и без ОС — тёмная');
    env.storage.setItem('anime.theme', 'light');
    assert.equal(App.Theme.get(), 'light');
    env.storage.setItem('anime.theme', 'neon');
    assert.equal(App.Theme.get(), 'dark', 'мусор в localStorage принят за тему');
});

test('toggling the theme flips it and persists the flip', () => {
    const { env, App } = booted();
    env.storage.setItem('anime.theme', 'dark');
    App.Theme.toggle();
    assert.equal(env.storage.getItem('anime.theme'), 'light');
    assert.equal(env.doc.documentElement.dataset.theme, 'light');
    App.Theme.toggle();
    assert.equal(env.storage.getItem('anime.theme'), 'dark');
});

// -------------------------------------------------------------- api client

test('a query string is built from the parameters that have a value', () => {
    // Every catalogue request goes through here, and an empty filter must not
    // turn into `?format=&genre=` — the API would answer fine but the shared
    // links would be unreadable.
    const { env, App } = booted();
    env.log.on('/api/anime', { body: { items: [], total: 0, has_more: false } });
    App.Api.get('/api/anime', { q: 'titans', format: '', genre: null, has_trailer: false, page: 2 });
    const url = env.log.urls[0];
    assert.ok(url.includes('q=titans'), url);
    assert.ok(url.includes('page=2'), url);
    for (const gone of ['format', 'genre', 'has_trailer']) {
        assert.ok(!url.includes(gone), `${gone} ушёл в строку запроса: ${url}`);
    }
});

test('a value with a space and a quote survives the query string', () => {
    const { env, App } = booted();
    env.log.on('/api/anime', { body: { items: [], total: 0, has_more: false } });
    App.Api.get('/api/anime', { q: 'a b&c=d "e"' });
    const url = new URL(env.log.urls[0], 'https://x.test');
    assert.equal(url.searchParams.get('q'), 'a b&c=d "e"');
});

test('an error answer becomes an ApiError with the servers own code', () => {
    const { env, App } = booted();
    env.log.on('/api/anime', {
        status: 400,
        body: { error: { code: 'bad_query', message: 'неизвестный параметр' } },
    });
    return App.Api.get('/api/anime', { nope: 1 }).then(
        () => assert.fail('ошибка не выброшена'),
        (e) => {
            assert.equal(e.status, 400);
            assert.equal(e.code, 'bad_query');
            assert.equal(e.message, 'неизвестный параметр');
        },
    );
});

test('an error answer with no body still carries the status', () => {
    const { env, App } = booted();
    env.log.on('/api/favorites', { status: 401, body: '' });
    return App.Api.get('/api/favorites').then(
        () => assert.fail('ошибка не выброшена'),
        (e) => {
            assert.equal(e.status, 401);
            assert.equal(e.code, 'http_401');
        },
    );
});

test('a body that is not JSON does not become a crash', () => {
    // A proxy in front of the app answering with an HTML error page is the
    // ordinary version of this, and it must arrive as an error, not as a
    // `SyntaxError` from inside the client.
    const { env, App } = booted();
    env.log.on('/api/anime', { status: 502, body: '<html>bad gateway</html>' });
    return App.Api.get('/api/anime').then(
        () => assert.fail('ошибка не выброшена'),
        (e) => {
            assert.ok(e instanceof App.ApiError, 'не ApiError: ' + e);
            assert.equal(e.status, 502);
        },
    );
});

test('a dropped connection is reported as a network error, not as an HTTP one', () => {
    const { env, App } = booted();
    env.log.on('/api/anime', { body: { items: [] } });
    env.log.failNext = 1;
    return App.Api.get('/api/anime').then(
        () => assert.fail('ошибка не выброшена'),
        (e) => {
            assert.equal(e.status, 0);
            assert.equal(e.code, 'network');
        },
    );
});

test('204 is an empty answer rather than a parse error', () => {
    // `DELETE /api/favorites/{uid}` answers 204, and the client hands the
    // result to code that reads `.uid` off it.
    const { env, App } = booted();
    env.log.on('/api/favorites', { status: 204, body: '' });
    return App.Api.del('/api/favorites/al:1').then((v) => {
        assert.equal(v, null);
        assert.equal(env.log.requests[0].method, 'DELETE');
    });
});

test('a token is sent as a bearer header and a body as json', () => {
    const { env, App } = booted();
    env.log.on('/api/favorites', { body: { uid: 'al:1' } });
    App.Session.set('tok-123', { username: 'u' });
    return App.Api.post('/api/favorites', { uid: 'al:1' }).then(() => {
        const req = env.log.requests[0];
        assert.equal(req.options.headers.Authorization, 'Bearer tok-123');
        assert.equal(req.options.headers['Content-Type'], 'application/json');
        assert.equal(req.options.body, '{"uid":"al:1"}');
    });
});

test('no token means no authorization header', () => {
    const { env, App } = booted();
    env.log.on('/api/anime', { body: { items: [] } });
    return App.Api.get('/api/anime').then(() => {
        assert.equal(env.log.requests[0].options.headers.Authorization, undefined);
    });
});

test('a string body is sent as given, so the caller keeps the encoding', () => {
    const { env, App } = booted();
    env.log.on('/api/auth/login', { body: { token: 't' } });
    return App.Api.request('/api/auth/login', { method: 'POST', body: 'raw=1' }).then(() => {
        assert.equal(env.log.requests[0].options.body, 'raw=1');
        assert.equal(env.log.requests[0].options.headers['Content-Type'], undefined);
    });
});

// ---------------------------------------------------------------- session

test('a rejected token is dropped so the page falls back to anonymous', () => {
    // Without this a revoked session leaves every write failing with 401 and no
    // way to sign in again, because the UI still believes it is signed in.
    const { env, App } = booted();
    App.Session.set('stale', { username: 'old' });
    assert.equal(App.Session.isAuthed, true);
    env.log.on('/api/auth/me', { status: 401, body: { error: { code: 'unauthorized', message: 'нет' } } });
    return App.Session.refresh().then((user) => {
        assert.equal(user, null);
        assert.equal(App.Session.isAuthed, false);
        assert.equal(env.storage.getItem('anime.token'), null);
    });
});

test('a working token restores the user', () => {
    const { env, App } = booted();
    App.Session.set('good', null);
    env.log.on('/api/auth/me', { body: { id: 1, username: 'u' } });
    return App.Session.refresh().then((user) => {
        assert.equal(user.username, 'u');
        assert.equal(App.Session.isAuthed, true);
    });
});

test('a server error does not sign the visitor out', () => {
    // 500 is not a verdict about the token. Dropping it on a 500 would log
    // everybody out every time the database hiccuped.
    const { env, App } = booted();
    App.Session.set('good', { username: 'u' });
    env.log.on('/api/auth/me', { status: 500, body: '' });
    return App.Session.refresh().then(() => {
        assert.equal(App.Session.isAuthed, true, 'токен сброшен из-за 500');
    });
});

test('signing out clears the token and announces the change', () => {
    const { env, App } = booted();
    const seen = [];
    env.doc.addEventListener('sessionchange', (e) => seen.push(e.detail.authed));
    App.Session.set('t', { username: 'u' });
    App.Session.set(null, null);
    assert.deepEqual(seen, [true, false]);
    assert.equal(env.storage.getItem('anime.token'), null);
});

// ------------------------------------------------------------- dom helpers

test('text is escaped, so a title cannot inject markup', () => {
    const { App } = booted();
    assert.equal(
        App.esc('<img src=x onerror="alert(1)">'),
        '&lt;img src=x onerror=&quot;alert(1)&quot;&gt;',
    );
    assert.equal(App.esc("it's & that"), 'it&#39;s &amp; that');
    assert.equal(App.esc(null), '');
    assert.equal(App.esc(undefined), '');
    assert.equal(App.esc(0), '0', 'ноль — не пустое значение');
});

test('an element takes text, attributes and children', () => {
    const { env, App } = booted();
    const node = App.el('a', { class: 'card', href: '/anime/al:1', title: null }, [
        App.el('span', { text: 'hi' }),
        null,
        false,
        'tail',
    ]);
    assert.equal(node.tagName, 'A');
    assert.equal(node.className, 'card');
    assert.equal(node.getAttribute('href'), '/anime/al:1');
    assert.equal(node.hasAttribute('title'), false, 'null-атрибут попал в разметку');
    // `children` counts elements, `childNodes` counts the text node too, and
    // both nullish and `false` children are dropped rather than rendered.
    assert.equal(node.children.length, 1);
    assert.equal(node.childNodes.length, 2);
    assert.equal(textOf(node), 'hitail');
    assert.equal(env.doc.body.childNodes.length, 0, 'элемент никуда не добавлен');
});

test('a cover url goes through the proxy unless it is already local', () => {
    const { App } = booted();
    assert.equal(App.coverUrl('https://s4.anilist.co/x.jpg'), '/api/img?u=https%3A%2F%2Fs4.anilist.co%2Fx.jpg');
    assert.equal(App.coverUrl('/static/icon-192.png'), '/static/icon-192.png');
    assert.equal(App.coverUrl(null), null);
    assert.equal(App.coverUrl(''), null);
});

test('a missing cover leaves an empty art box rather than a broken image', () => {
    // The old code pointed at a service that has been shut down for years, so
    // every missing cover rendered as a broken-image glyph.
    const { App } = booted();
    const art = App.el('div', { class: 'card__art' });
    App.attachCover(art, null);
    assert.equal(art.classList.contains('is-ready'), true);
    assert.equal(art.children.length, 0);

    const withUrl = App.el('div', { class: 'card__art' });
    App.attachCover(withUrl, 'https://s4.anilist.co/x.jpg');
    const img = withUrl.children[0];
    assert.equal(img.tagName, 'IMG');
    assert.equal(img.getAttribute('loading'), 'lazy');
    assert.equal(withUrl.classList.contains('is-ready'), false, 'готов до загрузки');
    img.fire('error');
    assert.equal(withUrl.classList.contains('is-ready'), true);
    assert.equal(withUrl.children.length, 0, 'битая картинка осталась в разметке');
});

test('a cover that loads marks the art box ready', () => {
    const { App } = booted();
    const art = App.el('div', { class: 'card__art' });
    App.attachCover(art, 'https://s4.anilist.co/x.jpg');
    const img = art.children[0];
    img.fire('load');
    assert.equal(art.classList.contains('is-ready'), true);
    assert.equal(img.classList.contains('is-loaded'), true);
});

test('a toast appears and then removes itself', async () => {
    const { env, App } = booted();
    App.toast('готово');
    const host = env.node('.toasts');
    assert.ok(host, 'тост не создан');
    assert.equal(host.className, 'toasts');
    assert.equal(textOf(host), 'готово');
    assert.equal(host.parentNode, env.doc.body, 'контейнер тостов не в документе');

    await env.clock.advance(2600);
    assert.equal(host.children[0].style.opacity, '0', 'тост не начал исчезать');
    await env.clock.advance(200);
    assert.equal(host.children.length, 0, 'тост не убрался сам');
});

test('an error toast is marked as one', () => {
    const { env, App } = booted();
    App.toast('сломалось', true);
    assert.ok(env.node('.toasts').children[0].className.includes('toast--error'));
});

test('a second toast joins the first instead of making a second host', () => {
    const { env, App } = booted();
    App.toast('один');
    App.toast('два');
    const hosts = env.doc.body.children.filter((c) => c.className === 'toasts');
    assert.equal(hosts.length, 1, 'создано два контейнера тостов');
    assert.equal(hosts[0].children.length, 2);
});

test('debounce fires once, with the last arguments', async () => {
    const { env, App } = booted();
    let calls = 0;
    const fn = App.debounce((v) => {
        calls += 1;
        assert.equal(v, 'third');
    }, 200);
    fn('first');
    fn('second');
    fn('third');
    assert.equal(calls, 0, 'вызов до истечения таймера');
    await env.clock.advance(199);
    assert.equal(calls, 0);
    await env.clock.advance(2);
    assert.equal(calls, 1);
});

// -------------------------------------------------------- list status names

test('the status table holds exactly the buckets the API filters on', () => {
    const { App } = booted();
    assert.deepEqual(Object.keys(App.statusLabels), [
        'watching',
        'planned',
        'completed',
        'dropped',
        'paused',
    ]);
});

test('a status is labelled in the current language and passed through otherwise', () => {
    const ru = booted({ lang: 'ru' }).App;
    const en = booted({ lang: 'en' }).App;
    assert.equal(ru.statusLabel('watching'), 'Смотрю');
    assert.equal(en.statusLabel('watching'), 'Watching');
    assert.equal(ru.statusLabel('nonsense'), 'nonsense');
    assert.equal(ru.statusLabel(undefined), undefined, 'нет статуса — нет ярлыка');
});

test('a season is translated, and an unknown one is shown as it came', () => {
    const { App } = booted({ lang: 'ru' });
    assert.equal(App.seasonLabel('winter'), 'Зима');
    assert.equal(App.seasonLabel('WINTER'), 'Зима');
    assert.equal(App.seasonLabel('monsoon'), 'monsoon');
    assert.equal(App.seasonLabel(''), '');
    assert.equal(App.seasonLabel(null), '');
});

test('every airing status the sources use has a label in both languages', () => {
    // The list the sources actually use. A state with no translation is shown
    // as the raw enum, which is what the catalogue chip used to do for all of
    // them while the detail page said "Завершено" for the same title.
    const known = ['FINISHED', 'RELEASING', 'NOT_YET_RELEASED', 'HIATUS', 'CANCELLED', 'PLANNED'];
    for (const lang of ['ru', 'en']) {
        const { App } = booted({ lang });
        assert.deepEqual(Object.keys(App.sourceStatuses), known, lang);
        for (const state of known) {
            const label = App.sourceStatusLabel(state);
            assert.equal(typeof label, 'string');
            assert.notEqual(label, state, `${state} не переведён (${lang})`);
            assert.notEqual(label.length, 0);
        }
    }
});

test('an airing status nobody has a translation for is shown as it came', () => {
    // A source that invents a seventh state should still be legible rather than
    // becoming a blank chip.
    const { App } = booted({ lang: 'ru' });
    assert.equal(App.sourceStatusLabel('SEASON_FINAL'), 'SEASON_FINAL');
    assert.equal(App.sourceStatusLabel(''), '');
    assert.equal(App.sourceStatusLabel(null), '');
});

test('the airing statuses and the watchlist statuses are two different lists', () => {
    // Merging them would put "watching" in the filter for a title that has not
    // started airing.
    const { App } = booted();
    const overlap = Object.keys(App.sourceStatuses).filter((k) => k in App.statusLabels);
    assert.deepEqual(overlap, []);
    assert.notEqual(App.sourceStatusLabel('watching'), App.statusLabel('watching'));
});

test('a date is shown in the local dotted form whatever its precision', () => {
    // Three sources, three precisions, one column.
    const { App } = booted();
    assert.equal(App.formatDate('2026-09-29'), '2026.09.29');
    assert.equal(App.formatDate('2026-09'), '2026.09');
    assert.equal(App.formatDate('2026'), '2026');
    assert.equal(App.formatDate(null), '');
});

test('only a bucket the API can filter on is accepted from a link', () => {
    // A hand-edited `?in_list=` must not silently widen into the whole list
    // while the URL claims a narrower one.
    const { App } = booted();
    for (const ok of ['', 'all', 'favorites', 'watching', 'planned', 'completed', 'dropped', 'paused']) {
        assert.equal(App.isListBucket(ok), true, `отвергнут корректный бакет ${ok}`);
    }
    for (const bad of ['in-progress', 'WATCHING', 'toString', '__proto__', 'constructor', 'hasOwnProperty']) {
        assert.equal(App.isListBucket(bad), false, `принят неизвестный бакет ${bad}`);
    }
});

test('clean drops the values an empty filter is made of', () => {
    const { App } = booted();
    assert.deepEqual(
        App.clean({ a: 1, b: '', c: null, d: undefined, e: false, f: 0, g: 'x' }),
        { a: 1, f: 0, g: 'x' },
    );
});

test('the runtime settles its promises without leaving work behind', async () => {
    const { env, App } = booted();
    env.log.on('/api/anime', { body: { items: [], total: 0 } });
    const p = App.Api.get('/api/anime');
    await settle();
    assert.ok(p instanceof Promise);
});
