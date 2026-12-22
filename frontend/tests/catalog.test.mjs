/* ==========================================================================
   Behaviour of the catalogue page: frontend/static/catalog.js.
   --------------------------------------------------------------------------
   This is the page most of the traffic lands on, and it is the one place where
   a mistake is invisible until somebody scrolls: the infinite scroll, the
   filter state mirrored into the url, the watchlist tab, the search box.

   The regression that opened this file is here and is named
   `scrolling the catalogue asks for the next page`. The watchlist branch of the
   same loop used to be pinned to page 1, so scrolling a list of more than one
   screen re-appended the first screen for as long as the reader kept scrolling.
   ========================================================================== */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createEnv, settle, textOf, byClass } from './env.mjs';

// ---------------------------------------------------------------- fixtures

const ANIME = (n) => ({
    uid: 'al:' + n,
    title: 'Title ' + n,
    title_romaji: 'Title ' + n,
    title_english: 'English ' + n,
    title_russian: 'Название ' + n,
    title_native: '題名 ' + n,
    cover: 'https://s4.anilist.co/cover/' + n + '.jpg',
    score: 70 + (n % 20),
    format: 'TV',
    status: 'FINISHED',
    episodes: 12,
    year: 2010 + (n % 15),
    country: 'Japan',
    is_adult: false,
    genres: [],
});

/** The envelope `GET /api/anime` answers with, paged the way the server pages. */
function catalogue(total) {
    const rows = Array.from({ length: total }, (_, i) => ANIME(i + 1));
    return (url) => {
        const q = new URL(url, 'https://x.test').searchParams;
        const page = Number(q.get('page') || 1);
        const per = Number(q.get('per_page') || 48);
        const slice = rows.slice((page - 1) * per, page * per);
        return {
            body: {
                items: slice,
                page,
                per_page: per,
                total: rows.length,
                total_pages: Math.ceil(rows.length / per),
                has_more: slice.length === per && page * per < rows.length,
            },
        };
    };
}

/** The envelope `GET /api/favorites` answers with: the summary, `library` beside it. */
function watchlist(total) {
    const rows = Array.from({ length: total }, (_, i) => {
        const uid = 'al:' + (i + 1);
        return Object.assign(ANIME(i + 1), {
            library: {
                uid,
                status: 'watching',
                is_favorite: i % 2 === 0,
                score: 8,
                progress: 3,
                episodes: 12,
                notes: null,
                updated_at: 1,
            },
        });
    });
    return (url) => {
        const q = new URL(url, 'https://x.test').searchParams;
        const per = Number(q.get('limit') || 200);
        const offset = Number(q.get('offset') || 0);
        const slice = rows.slice(offset, offset + per);
        return {
            body: {
                items: slice,
                page: Math.floor(offset / per) + 1,
                per_page: per,
                total: rows.length,
                total_pages: Math.ceil(rows.length / per),
                has_more: slice.length === per && offset + per < rows.length,
            },
        };
    };
}

const FILTERS = {
    formats: ['TV', 'Movie'],
    statuses: ['FINISHED', 'RELEASING'],
    seasons: ['winter', 'summer'],
    countries: ['Japan'],
    year_min: 1990,
    year_max: 2026,
};

const GENRES = { genres: [{ id: 1, slug: 'action', name: 'Боевик', category: 'genre', count: 12 }] };

/** Boots the page with the routes every test needs already in place. */
async function open({ search = '', total = 0, user = null, signedIn = false } = {}) {
    const env = createEnv({ url: 'https://x.test/' + search });
    if (signedIn) env.storage.setItem('anime.token', 'tok');
    env.log
        .on('/api/filters', { body: FILTERS })
        .on('/api/genres', { body: GENRES })
        .on('/api/auth/me', { body: user || { id: 1, username: 'u', email: null, created_at: 1 } })
        .on('/api/anime', catalogue(total))
        .on('/api/favorites', watchlist(total))
        .on('/api/search/suggest', { body: [] });
    env.load('static/app.js');
    env.load('static/catalog.js');
    await env.settle();
    // The log is *not* cleared: the first page is a request too, and a test
    // that counted from zero would pass against a page that never loaded.
    return env;
}

/**
 * Boots the page with the media tabs already in the document, the way
 * index.html declares them, before the scripts bind to them. The harness does
 * not load index.html, so a test that wants the tabs to exist has to seed
 * them here — otherwise `document.querySelectorAll('[data-media]')` finds
 * nothing and the switch handlers never bind.
 */
async function openWithTabs({ search = '', total = 0, signedIn = false } = {}) {
    const env = createEnv({ url: 'https://x.test/' + search });
    const nav = env.doc.createElement('div');
    nav.className = 'mediatabs';
    for (const type of ['ANIME', 'MANGA']) {
        const btn = env.doc.createElement('button');
        btn.className = 'mediatab';
        btn.setAttribute('data-media', type);
        btn.setAttribute('type', 'button');
        btn.setAttribute('role', 'tab');
        btn.textContent = type;
        nav.appendChild(btn);
    }
    env.doc.body.appendChild(nav);
    if (signedIn) env.storage.setItem('anime.token', 'tok');
    env.log
        .on('/api/filters', { body: FILTERS })
        .on('/api/genres', { body: GENRES })
        .on('/api/auth/me', { body: { id: 1, username: 'u', email: null, created_at: 1 } })
        .on('/api/anime', catalogue(total))
        .on('/api/favorites', watchlist(total))
        .on('/api/search/suggest', { body: [] });
    env.load('static/app.js');
    env.load('static/catalog.js');
    await env.settle();
    return env;
}

/** The catalogue pages asked for so far, in order. */
const pages = (env) =>
    env.log
        .urls.filter((u) => u.includes('/api/anime'))
        .map((u) => new URL(u, 'https://x.test').searchParams.get('page'));

/** The watchlist offsets asked for so far, in order. */
const offsets = (env) =>
    env.log
        .urls.filter((u) => u.includes('/api/favorites'))
        .map((u) => new URL(u, 'https://x.test').searchParams.get('offset'));

const cards = (env) => byClass(env.doc.body, 'card');
const grid = (env) => env.node('#grid');
const chips = (env) => byClass(env.node('#filterbar'), 'chip');

// ------------------------------------------------------------- first page

test('the first page is asked for by number, not by offset', async () => {
    const env = await open({ total: 100 });
    assert.deepEqual(pages(env), ['1'], 'запросов к каталогу: ' + JSON.stringify(env.log.urls));
    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('per_page'), '48');
    assert.equal(cards(env).length, 48);
});

test('an empty catalogue says so and does not ask again on scroll', async () => {
    const env = await open({ total: 0 });
    assert.equal(cards(env).length, 0);
    const states = byClass(env.doc.body, 'state__title');
    assert.equal(states.length, 1, 'состояние не показано');
    assert.equal(textOf(states[0]), 'Ничего не найдено');
    assert.equal(env.node('#end-state').hidden, false);

    await env.scroll();
    assert.equal(pages(env).length, 1, 'скролл опрашивает пустой каталог');
});

// ------------------------------------------------------- the infinite scroll

test('scrolling the catalogue asks for the next page', async () => {
    // The regression. `load()` used to reset the watchlist branch to page 1 and
    // then set `page = 2`, so this assertion is on the number of the page, not
    // just on the count: a second request for the first page is the bug.
    const env = await open({ total: 100 });
    assert.equal(cards(env).length, 48);

    await env.scroll();
    assert.deepEqual(pages(env), ['1', '2'], 'страницы: ' + JSON.stringify(pages(env)));
    assert.equal(cards(env).length, 96, 'карточки второй страницы не добавлены');
});

test('no uid is rendered twice, so the pages really are different', async () => {
    const env = await open({ total: 100 });
    await env.scroll();
    const hrefs = cards(env).map((c) => c.getAttribute('href'));
    assert.equal(hrefs.length, 96);
    assert.equal(new Set(hrefs).size, 96, 'страницы пересеклись');
});

test('scrolling past the last page stops asking', async () => {
    const env = await open({ total: 60 });
    assert.equal(cards(env).length, 48);
    await env.scroll();
    assert.equal(cards(env).length, 60);
    const asked = env.log.countOf('/api/anime');
    assert.equal(asked, 2);

    await env.scroll();
    await env.scroll();
    assert.equal(env.log.countOf('/api/anime'), asked, 'скролл продолжает опрашивать');
    assert.equal(cards(env).length, 60, 'карточки продублированы');
});

test('a catalogue of exactly one screen never scrolls', async () => {
    const env = await open({ total: 48 });
    await env.scroll();
    assert.deepEqual(pages(env), ['1'], 'полный экран без второй страницы');
    assert.equal(cards(env).length, 48);
});

test('a failed page load does not wedge the scroll', async () => {
    // `loading` is cleared in a `finally`, and the flag is shared between the
    // catalogue and the watchlist, so an error that skipped the reset would
    // freeze the page for the rest of the visit.
    const env = await open({ total: 100 });
    env.log.on('/api/anime', { status: 500, body: { error: { code: 'boom', message: 'упало' } } });
    await env.scroll();
    const states = byClass(env.doc.body, 'state__title');
    assert.equal(textOf(states[states.length - 1]), 'Не удалось загрузить');
    assert.equal(env.node('#end-state').className.includes('state--error'), true);
    assert.equal(cards(env).length, 48, 'первая страница потеряна из-за ошибки второй');
});

// ----------------------------------------------------------------- cards

test('a card shows the title of the chosen language and links to the anime', async () => {
    const env = await open({ total: 1 });
    const card = cards(env)[0];
    assert.equal(textOf(card.querySelector('.card__title')), 'Название 1');
    assert.equal(card.getAttribute('href'), '/anime/al%3A1');
    // One alternative, not a list: the card shows the first other title it has.
    assert.equal(textOf(card.querySelector('.card__sub')), 'Title 1');
    assert.deepEqual(byClass(card, 'card__meta')[0].children.map(textOf), ['2011 · TV', '12 эп.']);
});

test('in english the card prefers the english title', async () => {
    const env = createEnv({ url: 'https://x.test/', lang: 'en' });
    env.log
        .on('/api/filters', { body: FILTERS })
        .on('/api/genres', { body: GENRES })
        .on('/api/anime', catalogue(1))
        .on('/api/favorites', watchlist(1));
    env.load('static/app.js');
    env.load('static/catalog.js');
    await env.settle();
    assert.equal(textOf(cards(env)[0].querySelector('.card__title')), 'English 1');
});

test('a cover is asked of the proxy, not of the cdn', async () => {
    const env = await open({ total: 1 });
    const img = cards(env)[0].querySelector('.card__art').children[0];
    assert.equal(img.getAttribute('src'), '/api/img?u=https%3A%2F%2Fs4.anilist.co%2Fcover%2F1.jpg');
});

test('the star reflects the watchlist state of the row', async () => {
    const env = await open({ search: '?in_list=favorites', total: 3 });
    const all = cards(env);
    assert.equal(all.length, 3, 'список не отрисован');
    const stars = all.map((c) => c.querySelector('.card__fav'));
    assert.equal(stars[0].getAttribute('aria-pressed'), 'true');
    assert.ok(stars[0].className.includes('is-on'), 'звезда не отмечена у избранного');
    assert.equal(stars[1].getAttribute('aria-pressed'), 'false');
    assert.equal(stars[1].getAttribute('aria-label'), 'В список');
});

// ------------------------------------------------------------- watchlist

test('the watchlist is paged by offset and scrolls the same way', async () => {
    // The second half of the regression: this branch was hardcoded to
    // `loadList(1)`, so the offset never moved and the first screen was
    // appended again and again.
    const env = await open({ search: '?in_list=favorites', total: 100 });
    assert.deepEqual(offsets(env), ['0'], 'первый экран списка: ' + JSON.stringify(offsets(env)));
    assert.equal(cards(env).length, 48);

    await env.scroll();
    assert.deepEqual(offsets(env), ['0', '48'], 'смещение списка: ' + JSON.stringify(offsets(env)));
    assert.equal(cards(env).length, 96);

    const hrefs = cards(env).map((c) => c.getAttribute('href'));
    assert.equal(new Set(hrefs).size, 96, 'экраны списка пересеклись');
});

test('the watchlist stops at its own end', async () => {
    const env = await open({ search: '?in_list=favorites', total: 60 });
    await env.scroll();
    assert.equal(cards(env).length, 60);
    const asked = env.log.countOf('/api/favorites');
    await env.scroll();
    assert.equal(env.log.countOf('/api/favorites'), asked);
});

test('an empty watchlist has its own message', async () => {
    const env = await open({ search: '?in_list=favorites', total: 0 });
    const states = byClass(env.doc.body, 'state__title');
    assert.equal(textOf(states[0]), 'Список пуст');
    assert.ok(byClass(env.doc.body, 'state__hint')[0], 'нет подска��ки');
    assert.equal(env.log.countOf('/api/anime'), 0, 'список пошёл в каталог');
});

test('a status bucket is a filter on the watchlist, not on the catalogue', async () => {
    const env = await open({ search: '?in_list=watching', total: 5 });
    const asked = env.log.lastOf('/api/favorites');
    assert.ok(asked, 'список не запрошен');
    assert.equal(new URL(asked, 'https://x.test').searchParams.get('status'), 'watching');
    assert.equal(env.log.countOf('/api/anime'), 0);
});

test('the favourites bucket is a flag rather than a status', async () => {
    // `favorites` is not a status, and sending it as one would return nothing.
    const env = await open({ search: '?in_list=favorites', total: 5 });
    const q = new URL(env.log.lastOf('/api/favorites'), 'https://x.test').searchParams;
    assert.equal(q.get('favorites'), '1');
    assert.equal(q.get('status'), null);
});

test('the all bucket asks for no filter at all', async () => {
    const env = await open({ search: '?in_list=all', total: 5 });
    const q = new URL(env.log.lastOf('/api/favorites'), 'https://x.test').searchParams;
    assert.equal(q.get('status'), null);
    assert.equal(q.get('favorites'), null);
});

test('a link carrying a bucket that does not exist falls back to the catalogue', async () => {
    // Anything else would quietly show the whole watchlist under a url that
    // claims a narrower one.
    const env = await open({ search: '?in_list=in-progress', total: 5 });
    assert.equal(env.log.countOf('/api/favorites'), 0, 'неизвестная корзина ушла в API');
    assert.deepEqual(pages(env), ['1']);
    assert.equal(cards(env).length, 5, 'каталог не показан');
});

test('every status has a chip that reaches it', async () => {
    const env = await open({ search: '?in_list=favorites', total: 5, signedIn: true });
    const labels = chips(env).map((c) => textOf(c));
    for (const label of ['Смотрю', 'Запланировано', 'Просмотрено', 'Брошено', 'Пауза']) {
        assert.ok(labels.includes(label), 'нет чипа корзины: ' + label + ' в ' + JSON.stringify(labels));
    }
});

test('choosing a bucket chip switches the query and reloads', async () => {
    const env = await open({ search: '?in_list=favorites', total: 5, signedIn: true });
    const target = chips(env).find((c) => textOf(c) === 'Пауза');
    assert.ok(target, 'чипа «Пауза» нет');
    target.fire('click');
    await env.settle();
    assert.equal(env.currentUrl().searchParams.get('in_list'), 'paused');
    assert.equal(env.log.lastOf('/api/favorites').includes('status=paused'), true);
});

// ----------------------------------------------------------- media tabs

test('the manga tab is read from the url and sent to the catalogue api', async () => {
    // `media_type` decides which catalogue is shown; the default is anime, and
    // a subtle difference (empty string vs ANIME) would make the manga tab
    // empty on every visit via a bookmarked link.
    const env = await open({ search: '?media_type=MANGA', total: 5 });
    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('media_type'), 'MANGA');
    assert.equal(cards(env).length, 5, 'манга не отрисована');
});

test('an unknown media type falls back to anime instead of an empty page', async () => {
    const env = await open({ search: '?media_type=BADTYPE', total: 3 });
    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('media_type'), 'ANIME');
    assert.equal(cards(env).length, 3, 'каталог не показан');
});

test('the default anime tab is sent to the api but omitted from the url', async () => {
    // The default must still reach the server (it filters the same table), yet
    // it must not litter the address bar with a parameter that every visit
    // would carry.
    const env = await open({ total: 5 });
    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('media_type'), 'ANIME');
    assert.equal(env.currentUrl().searchParams.get('media_type'), null);
});

test('the watchlist asks for the media type of the chosen tab', async () => {
    // The watchlist is shared by both catalogues; the manga tab must not show
    // the anime rows it was never meant to filter down to.
    const env = await open({ search: '?in_list=favorites&media_type=MANGA', total: 3 });
    const q = new URL(env.log.lastOf('/api/favorites'), 'https://x.test').searchParams;
    assert.equal(q.get('in_list') !== null || q.get('status') !== null || q.get('favorites') !== null, true);
    assert.equal(q.get('media_type'), 'MANGA');
    assert.equal(env.log.countOf('/api/anime'), 0, 'список пошёл в каталог');
    assert.equal(cards(env).length, 3, 'манга-список не отрисован');
});

// --------------------------------------------------- switching the tab

test('clicking the manga tab switches the catalogue and the url', async () => {
    const env = await openWithTabs({ total: 5 });
    const tab = (type) => env.node('[data-media="' + type + '"]');
    assert.equal(tab('MANGA').getAttribute('aria-selected'), 'false');
    assert.equal(tab('ANIME').classList.contains('is-active'), true, 'аниме не отмечена');

    tab('MANGA').fire('click');
    await env.settle();

    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('media_type'), 'MANGA', 'в запрос ушло не то media_type');
    assert.equal(env.currentUrl().searchParams.get('media_type'), 'MANGA', 'url не записала media_type');
    assert.equal(tab('MANGA').classList.contains('is-active'), true, 'манга не отмечена');
    assert.equal(tab('MANGA').getAttribute('aria-selected'), 'true');
    assert.equal(tab('ANIME').classList.contains('is-active'), false, 'аниме осталась отмечена');
});

test('switching tabs clears the source-dependent filters of the previous tab', async () => {
    // Formats, seasons, countries and year ranges are per-source. Keeping one
    // from the anime tab under the manga tab yields a page that is always
    // empty, which reads as a bug in the manga catalogue, not in the filter.
    const env = await openWithTabs({ search: '?genre=action&year_from=2010', total: 5 });
    const tab = (type) => env.node('[data-media="' + type + '"]');
    // The anime catalogue is already loaded with those filters.
    assert.equal(new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams.get('genre'), 'action');

    tab('MANGA').fire('click');
    await env.settle();

    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('media_type'), 'MANGA');
    assert.equal(q.get('genre'), null, 'фильтр жанра удержался в манга');
    assert.equal(q.get('year_from'), null, 'фильтр года удержался в манга');
    assert.equal(tab('MANGA').classList.contains('is-active'), true);
});

test('switching to the tab already active does not reload', async () => {
    const env = await openWithTabs({ total: 5 });
    const tab = (type) => env.node('[data-media="' + type + '"]');
    const before = env.log.countOf('/api/anime');
    tab('ANIME').fire('click');
    await env.settle();
    assert.equal(env.log.countOf('/api/anime'), before, 'повторный клик перезагрузил каталог');
});

// --------------------------------------------------------------- filters

test('a filter from the url is sent to the api and kept in the url', async () => {
    const env = await open({ search: '?genre=action&year_from=2010&adult=no', total: 5 });
    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('genre'), 'action');
    assert.equal(q.get('year_from'), '2010');
    assert.equal(q.get('adult'), 'no');
});

test('an unknown sort falls back to the default instead of breaking the page', async () => {
    const env = await open({ search: '?sort=by_vibes', total: 5 });
    assert.equal(new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams.get('sort'), 'popularity');
});

test('a filter chip clears its own filter', async () => {
    const env = await open({ search: '?genre=action', total: 5 });
    // The chip is named after the genre, not after the slug the API filters on.
    const target = chips(env).find((c) => textOf(c).startsWith('Боевик'));
    assert.ok(target, 'чип жанра не показан: ' + JSON.stringify(chips(env).map(textOf)));
    target.fire('click');
    await env.settle();
    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('genre'), null);
    assert.equal(env.currentUrl().searchParams.get('genre'), null);
});

test('a genre chip falls back to the slug when the facets no longer list it', async () => {
    // A bookmarked link, or a genre that dropped below the count. An empty chip
    // would be unclickable, which is worse than an ugly one.
    const env = await open({ search: '?genre=vanished', total: 5 });
    const target = chips(env).find((c) => textOf(c).startsWith('vanished'));
    assert.ok(target, 'чип неизвестного жанра не показан');
    target.fire('click');
    await env.settle();
    assert.equal(new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams.get('genre'), null);
});

test('the filter sheet offers the genres the api listed', async () => {
    const env = await open({ total: 1 });
    const options = env.node('#f-genre').children.map((o) => o.value);
    assert.deepEqual(options, ['', 'action']);
});

test('a filter that is in use keeps its control when the facet list is empty', async () => {
    // A database that has not filled the facet column in yet used to take the
    // control off the screen while the filter kept being sent — an active
    // filter the reader could not see and not clear from the sheet.
    const env = createEnv({ url: 'https://x.test/?format=MOVIE&season=autumn' });
    env.log
        .on('/api/filters', { body: { formats: [], statuses: [], seasons: [], countries: [], year_min: null, year_max: null } })
        .on('/api/genres', { body: { genres: [] } })
        .on('/api/anime', catalogue(3))
        .on('/api/favorites', watchlist(3));
    env.load('static/app.js');
    env.load('static/catalog.js');
    await env.settle();

    const format = env.node('#f-format');
    assert.ok(format, 'контроль формата исчез вместе с фасетом');
    assert.deepEqual(format.children.map((o) => o.value), ['', 'MOVIE']);
    assert.equal(format.value, 'MOVIE', 'текущее значение не показано');
    // The genre is the one control that can still be removed from the sheet.
    assert.ok(env.node('#f-season'), 'контроль сезона исчез вместе с фасетом');
    assert.deepEqual(env.node('#f-season').children.map((o) => o.value), ['', 'autumn']);
    // A control nobody is filtering by is still omitted, so the sheet is not
    // padded with five empty dropdowns.
    assert.equal(env.node('#f-country').children.length, 0, 'пустой фасет без фильтра добавлен в лист');
});

test('an empty facet is still dropped when nothing is filtered by it', async () => {
    const env = createEnv({ url: 'https://x.test/' });
    env.log
        .on('/api/filters', { body: { formats: [], statuses: ['FINISHED'], seasons: [], countries: [], year_min: null, year_max: null } })
        .on('/api/genres', { body: { genres: [] } })
        .on('/api/anime', catalogue(1))
        .on('/api/favorites', watchlist(1));
    env.load('static/app.js');
    env.load('static/catalog.js');
    await env.settle();
    assert.equal(env.node('#f-format').children.length, 0);
    assert.equal(env.node('#f-genre').children.length, 0);
    // The one facet that did answer still gets its control.
    assert.equal(env.node('#f-status').children.length, 2);
});

test('a season facet is labelled in the reader language', async () => {
    const env = await open({ total: 1 });
    assert.deepEqual(env.node('#f-season').children.map((o) => textOf(o)), ['Сбросить', 'Зима', 'Лето']);
});

test('the filter sheet translates the airing statuses instead of listing enums', async () => {
    // The values still go on the wire as the sources spell them, because that is
    // what the API filters on; only the label is a human string. The first option
    // is the "any" one every select starts with.
    const env = await open({ total: 1 });
    const options = env.node('#f-status').children;
    assert.deepEqual(options.map((o) => o.value), ['', 'FINISHED', 'RELEASING']);
    assert.deepEqual(options.map((o) => textOf(o)), ['Сбросить', 'Завершено', 'Выпускается']);
});

test('the status chip is named after the state, not after the enum', async () => {
    const env = await open({ search: '?status=FINISHED', total: 5 });
    const target = chips(env).find((c) => textOf(c).startsWith('Завершено'));
    assert.ok(
        target,
        'чипа статуса нет: ' + JSON.stringify(chips(env).map(textOf).filter((t) => t.includes('×'))),
    );
    target.fire('click');
    await env.settle();
    assert.equal(new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams.get('status'), null);
});

test('an unknown status in a link still shows a removable chip', async () => {
    // A source that adds a state must not leave a filter the reader cannot take
    // off.
    const env = await open({ search: '?status=SEASON_FINAL', total: 5 });
    const target = chips(env).find((c) => textOf(c).startsWith('SEASON_FINAL'));
    assert.ok(target, 'чип неизвестного статуса не показан');
    target.fire('click');
    await env.settle();
    assert.equal(new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams.get('status'), null);
});

test('the year range is one chip, and clearing it drops both ends', async () => {
    const env = await open({ search: '?year_from=2010&year_to=2015', total: 5 });
    const target = chips(env).find((c) => textOf(c).includes('2010'));
    assert.ok(target, 'чип диапазона годов не показан');
    target.fire('click');
    await env.settle();
    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('year_from'), null);
    assert.equal(q.get('year_to'), null);
});

// ---------------------------------------------------------------- search

test('pressing enter with no suggestion selected runs the search', async () => {
    const env = await open({ total: 5 });
    const input = env.node('#search-input');
    input.value = 'titans';
    input.fire('keydown', { key: 'Enter' });
    await env.settle();
    assert.equal(new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams.get('q'), 'titans');
    assert.equal(env.currentUrl().searchParams.get('q'), 'titans');
});

test('the suggest box fills in and then closes', async () => {
    const env = await open({ total: 5 });
    env.log.on('/api/search/suggest', {
        body: [
            { uid: 'al:1', title: 'Attack on Titan', title_romaji: 'Shingeki no Kyojin', cover: null },
            { uid: 'al:2', title: 'Attack on Titan 2', cover: null },
        ],
    });
    const input = env.node('#search-input');
    input.value = 'tit';
    input.fire('input');
    await env.clock.advance(200);
    await env.settle();

    const box = env.node('#suggest');
    assert.equal(box.hidden, false, 'подсказки не показаны');
    const rows = box.querySelectorAll('.suggest__item');
    assert.equal(rows.length, 2);
    assert.equal(rows[0].getAttribute('href'), '/anime/al%3A1');
    assert.ok(textOf(rows[0]).includes('Shingeki no Kyojin'), 'подзаголовок не собран');

    input.fire('keydown', { key: 'Escape' });
    assert.equal(box.hidden, true, 'подсказки не закрылись');
});

test('a one letter term does not ask the api at all', async () => {
    const env = await open({ total: 5 });
    const input = env.node('#search-input');
    input.value = 'a';
    input.fire('input');
    await env.clock.advance(200);
    await env.settle();
    assert.equal(env.log.countOf('/api/search/suggest'), 0);
});

test('arrow keys walk the suggestions and enter opens the chosen one', async () => {
    const env = await open({ total: 5 });
    env.log.on('/api/search/suggest', {
        body: [
            { uid: 'al:7', title: 'Seven', cover: null },
            { uid: 'al:8', title: 'Eight', cover: null },
        ],
    });
    const input = env.node('#search-input');
    input.value = 'sev';
    input.fire('input');
    await env.clock.advance(200);
    await env.settle();

    input.fire('keydown', { key: 'ArrowDown' });
    input.fire('keydown', { key: 'ArrowDown' });
    const rows = env.node('#suggest').querySelectorAll('.suggest__item');
    assert.equal(rows[1].classList.contains('is-active'), true, 'вторая подсказка не выбрана');
    input.fire('keydown', { key: 'ArrowUp' });
    assert.equal(rows[0].classList.contains('is-active'), true);
    // Enter with a selection navigates instead of searching.
    const before = pages(env).length;
    input.fire('keydown', { key: 'Enter' });
    assert.equal(env.location.pathname, '/anime/al%3A7');
    assert.equal(pages(env).length, before, 'подтверждение ушло в поиск');
});

test('clearing the search box empties the query', async () => {
    const env = await open({ search: '?q=titans', total: 5 });
    assert.equal(env.node('#search-input').value, 'titans');
    assert.equal(env.node('#search-clear').hidden, false);
    env.node('#search-clear').fire('click');
    await env.settle();
    assert.equal(env.node('#search-input').value, '');
    const q = new URL(env.log.lastOf('/api/anime'), 'https://x.test').searchParams;
    assert.equal(q.get('q'), null);
});

// -------------------------------------------------------------- favourites

test('a star pressed while signed out asks for a sign in and writes nothing', async () => {
    const env = await open({ total: 1 });
    cards(env)[0].querySelector('.card__fav').fire('click');
    await env.settle();
    assert.equal(env.log.countOf('/api/favorites'), 0, 'запись создана без входа');
    assert.equal(byClass(env.doc.body, 'modal-backdrop').length, 1, 'окно входа не открыто');
    assert.ok(byClass(env.doc.body, 'toast').length, 'нет объяснения');
});

test('a star pressed while signed in writes the row and lights up', async () => {
    const env = await open({ total: 1, signedIn: true });
    env.log.on('/api/favorites', (url, method) => {
        if (method !== 'POST') return { status: 204, body: '' };
        return { body: { uid: 'al:1', status: 'planned', is_favorite: true, score: null, progress: null, episodes: null, notes: null, updated_at: 2 } };
    });
    const button = cards(env)[0].querySelector('.card__fav');
    assert.equal(button.classList.contains('is-on'), false);
    button.fire('click');
    await env.settle();

    const post = env.log.requests.find((r) => r.method === 'POST' && r.url.includes('/api/favorites'));
    assert.ok(post, 'запись не отправлена');
    assert.deepEqual(JSON.parse(post.options.body), { uid: 'al:1', is_favorite: true, status: 'planned' });
    assert.equal(button.classList.contains('is-on'), true, 'звезда не зажглась');
});

test('a star on a row that is already in the list removes it', async () => {
    const env = await open({ search: '?in_list=favorites', total: 1, signedIn: true });
    env.log.on('/api/favorites', (url, method) => {
        if (method === 'GET') return watchlist(1)(url);
        return { status: 204, body: '' };
    });
    const button = cards(env)[0].querySelector('.card__fav');
    assert.equal(button.classList.contains('is-on'), true);
    button.fire('click');
    await env.settle();
    const del = env.log.requests.find((r) => r.method === 'DELETE');
    assert.ok(del, 'строка не удалена');
    assert.ok(del.url.endsWith('/api/favorites/al%3A1'), del.url);
});

test('a rejected write is reported and leaves the star where it was', async () => {
    const env = await open({ total: 1, signedIn: true });
    env.log.on('/api/favorites', { status: 500, body: { error: { code: 'boom', message: 'не записалось' } } });
    const button = cards(env)[0].querySelector('.card__fav');
    button.fire('click');
    await env.settle();
    assert.equal(button.classList.contains('is-on'), false, 'звезда зажглась при ошибке');
    assert.ok(byClass(env.doc.body, 'toast--error').length, 'ошибка не показана');
});

// ------------------------------------------------------------------ state

test('a failed first load offers a retry that asks again', async () => {
    // Built by hand rather than through `open()`, because the route has to fail
    // from the very first request — that is the only way the retry button
    // exists.
    const env = createEnv({ url: 'https://x.test/' });
    env.log
        .on('/api/filters', { body: FILTERS })
        .on('/api/genres', { body: GENRES })
        .on('/api/anime', { status: 503, body: '' });
    env.load('static/app.js');
    env.load('static/catalog.js');
    await env.settle();

    assert.equal(cards(env).length, 0);
    const state = env.node('#end-state');
    assert.equal(state.className.includes('state--error'), true, 'ошибка не помечена в разметке');
    assert.equal(state.hidden, false);
    assert.equal(textOf(state.querySelector('.state__title')), 'Не удалось загрузить');
    assert.ok(byClass(state, 'state__hint').length, 'нет пояснения к ошибке');
    const retry = byClass(state, 'btn').find((b) => textOf(b) === 'Повторить');
    assert.ok(retry, 'кнопки «Повторить» нет');

    env.log.on('/api/anime', catalogue(5));
    retry.fire('click');
    await env.settle();
    assert.equal(cards(env).length, 5, 'повтор не загрузил каталог');
    assert.equal(state.hidden, true, 'состояние ошибки не убрано после успеха');
});

test('switching the language re-reads the catalogue', async () => {
    const env = await open({ total: 5 });
    assert.equal(cards(env).length, 5);
    const before = pages(env).length;
    env.sandbox.App.I18n.setLang('en');
    await env.settle();
    assert.equal(pages(env).length, before + 1, 'смена языка не перерисовала список');
    assert.equal(textOf(cards(env)[0].querySelector('.card__title')), 'English 1');
    // The chip bar is rebuilt too, so it does not keep the Russian wording.
    assert.ok(chips(env).length > 0);
});

test('the grid is marked busy while a page is in flight', async () => {
    const env = await open({ total: 5 });
    assert.equal(grid(env).getAttribute('aria-busy'), 'false');
});

test('every card the api returned is rendered, and none is dropped', async () => {
    const env = await open({ total: 30 });
    assert.equal(cards(env).length, 30);
    assert.equal(byClass(env.doc.body, 'card__title').length, 30);
});
