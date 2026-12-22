/* ==========================================================================
   Behaviour of the pages screen: frontend/static/pages.js.
   --------------------------------------------------------------------------
   The page lists the documents the collector fetched — title, host, date,
   depth — and nothing else. The tests drive it through the same env the other
   suites use: load the script, read what the body shows.
   ========================================================================== */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createEnv, settle, textOf, byClass } from './env.mjs';

// ---------------------------------------------------------------- fixtures

const PAGES = (n) => Array.from({ length: n }, (_, i) => ({
    id: i + 1,
    url: 'https://example.test/page/' + (i + 1),
    host: 'example.test',
    title: 'Page ' + (i + 1),
    description: 'Description ' + (i + 1),
    lang: 'ru',
    depth: 1,
    status_code: 200,
    fetched_at: 1_700_000_000 + i,
    failed: false,
}));

/** The envelope `GET /api/pages` answers with, paged the way the server pages. */
function pagesEnvelope(rows) {
    return (url) => {
        const q = new URL(url, 'https://x.test').searchParams;
        const per = Number(q.get('per_page') || 24);
        const page = Number(q.get('page') || 1);
        const slice = rows.slice((page - 1) * per, page * per);
        return {
            body: {
                items: slice,
                page,
                per_page: per,
                total: rows.length,
                total_pages: Math.ceil(rows.length / per) || 1,
                has_more: page * per < rows.length,
            },
        };
    };
}

async function open({ search = '', total = 0, status = 200 } = {}) {
    const env = createEnv({ url: 'https://x.test/pages.html' + search });
    env.log
        .on('/api/auth/me', { body: { id: 1, username: 'u', email: null, created_at: 1 } })
        .on('/api/pages', status === 200 ? pagesEnvelope(PAGES(total)) : { status: 500, body: { error: { code: 'boom', message: 'down' } } });
    env.load('static/app.js');
    env.load('static/pages.js');
    await env.settle();
    return env;
}

const list = (env) => env.node('#pages-list');
const pageNodes = (env) => byClass(list(env), 'page');
const status = (env) => env.node('#pages-status');
const empty = (env) => env.node('#pages-empty');
const pager = (env) => env.node('#pages-pager');

// ------------------------------------------------------ the first paint

test('the first page of collected pages is rendered with title and host', async () => {
    const env = await open({ total: 3 });
    const cards = pageNodes(env);
    assert.equal(cards.length, 3, 'страницы не отрисованы');
    assert.equal(textOf(cards[0].querySelector('.page__title')), 'Page 1');
    assert.equal(textOf(cards[0].querySelector('.page__host')), 'example.test');
    const hrefs = cards.map((c) => c.getAttribute('href'));
    assert.deepEqual(hrefs, ['https://example.test/page/1', 'https://example.test/page/2', 'https://example.test/page/3']);
});

test('the catalogue asks for the page, the size and the default sort', async () => {
    const env = await open({ total: 2 });
    const q = new URL(env.log.lastOf('/api/pages'), 'https://x.test').searchParams;
    assert.equal(q.get('page'), '1');
    assert.equal(q.get('per_page'), '24');
    assert.equal(q.get('sort'), 'recent');
});

// ---------------------------------------------------------- search and sort

test('typing a query narrows the request and debounces before it fires', async () => {
    const env = await open({ total: 5 });
    const before = env.log.countOf('/api/pages');
    const input = env.node('#pages-search');
    input.value = 'Page 2';
    input.fire('input');
    // Nothing fires before the debounce window — the page must not be asked
    // for on the first keystroke.
    await env.settle();
    assert.equal(env.log.countOf('/api/pages'), before, 'запрос ушёл до дебаунса');

    await env.clock.advance(300);
    await env.settle();
    const q = new URL(env.log.lastOf('/api/pages'), 'https://x.test').searchParams;
    assert.equal(q.get('q'), 'Page 2');
    assert.equal(q.get('page'), '1', 'поиск должен стартовать с первой страницы');
});

test('changing the sort order re-fetches with that order', async () => {
    const env = await open({ total: 5 });
    const select = env.node('#pages-sort');
    select.value = 'title';
    select.fire('change');
    await env.settle();
    const q = new URL(env.log.lastOf('/api/pages'), 'https://x.test').searchParams;
    assert.equal(q.get('sort'), 'title');
    assert.equal(q.get('page'), '1');
});

test('a link carrying a bad sort falls back to recent instead of breaking the page', async () => {
    const env = await open({ search: '?sort=by_vibes', total: 3 });
    const q = new URL(env.log.lastOf('/api/pages'), 'https://x.test').searchParams;
    assert.equal(q.get('sort'), 'recent');
});

// -------------------------------------------------------------- pagination

test('a catalogue of one page shows no pager', async () => {
    const env = await open({ total: 3 });
    assert.equal(pager(env).hidden, true, 'пагинатор лишний на одной странице');
});

test('the pager walks to the next page', async () => {
    // One request answers whatever the page asks for, so a pager that ignored
    // the query would keep showing the same first screen forever.
    const env = await open({ total: 25 });
    const next = env.node('#pages-next');
    assert.equal(next.disabled, false, 'есть больше страниц, но next отключён');
    next.fire('click');
    await env.settle();
    const q = new URL(env.log.lastOf('/api/pages'), 'https://x.test').searchParams;
    assert.equal(q.get('page'), '2', 'следующая страница не запрошена');
});

// ------------------------------------------------------------------ states

test('an empty list says so and not "nothing found"', async () => {
    const env = await open({ total: 0 });
    assert.equal(empty(env).hidden, false, 'пустое состояние не показано');
    assert.equal(textOf(empty(env).querySelector('.pages__empty-title')), 'Страниц пока нет');
    assert.equal(pageNodes(env).length, 0);
});

test('a failed load reports the error instead of a blank page', async () => {
    const env = await open({ total: 3, status: 500 });
    assert.equal(status(env).hidden, false, 'сообщение об ошибке скрыто');
    assert.equal(status(env).className.includes('is-error'), true);
    assert.equal(textOf(status(env)), 'Не удалось загрузить список');
    assert.equal(pageNodes(env).length, 0);
});
