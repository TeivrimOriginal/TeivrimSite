/* ==========================================================================
   Behaviour of the page reader: frontend/static/page.js.
   --------------------------------------------------------------------------
   The screen reads one collected page through `GET /api/pages/{id}` and shows
   its title, description, headings, text, links and images. The tests drive it
   through the shared env: load the scripts, look at what the reader renders.
   ========================================================================== */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createEnv, textOf, byClass } from './env.mjs';

// ---------------------------------------------------------------- fixtures

function detail(overrides) {
    return Object.assign({
        id: 42,
        url: 'https://example.test/article/42',
        host: 'example.test',
        canonical: 'https://example.test/article/42',
        title: 'Большая статья',
        description: 'Краткое описание статьи',
        lang: 'ru',
        depth: 1,
        headings: ['Раздел первый', 'Раздел второй'],
        text: 'Первый абзац.\nВторой абзац.',
        links: [
            { url: 'https://example.test/next', text: 'Дальше' },
            { url: 'javascript:alert(1)', text: 'Опасная' },
        ],
        images: [
            'https://example.test/pic.png',
            'javascript:alert(2)',
        ],
        status_code: 200,
        content_hash: 'abc',
        etag: null,
        error: null,
        fetched_at: 1_700_000_000,
        created_at: 1_700_000_000,
        updated_at: 1_700_000_000,
    }, overrides);
}

async function open({ record = detail(), status = 200, path = '/page/42' } = {}) {
    const env = createEnv({ url: 'https://x.test' + path });
    env.log.on('/api/pages', {
        status,
        body: status === 200
            ? record
            : { error: { code: status === 404 ? 'not_found' : 'boom', message: 'нет' } },
    });
    env.load('static/app.js');
    env.load('static/page.js');
    await env.settle();
    return env;
}

const root = (env) => env.node('#page-root');
const titles = (env) => byClass(root(env), 'pageview__title').map(textOf);
const sectionTitles = (env) => byClass(root(env), 'pageview__section-title').map(textOf);
const section = (env, title) => byClass(root(env), 'pageview__section')
    .find((s) => textOf(s.querySelector('.pageview__section-title')) === title);
const meta = (env) => byClass(root(env), 'pageview__meta-item').map(textOf);

// ------------------------------------------------------------ the record

test('the page is fetched by the id in the address', async () => {
    const env = await open();
    assert.equal(env.log.lastOf('/api/pages/42'), '/api/pages/42');
});

test('an id may come from the query string when the path does not carry it', async () => {
    const env = await open({ path: '/page?id=42' });
    assert.equal(env.log.lastOf('/api/pages/42'), '/api/pages/42');
    assert.equal(titles(env)[0], 'Большая статья');
});

test('the first paint shows the title, description and the record facts', async () => {
    const env = await open();
    assert.deepEqual(titles(env), ['Большая статья']);
    assert.equal(textOf(root(env).querySelector('.pageview__desc')), 'Краткое описание статьи');
    const rows = meta(env);
    assert.equal(rows.some((r) => r.includes('example.test')), true, 'хоста нет в шапке');
    assert.equal(rows.some((r) => r.startsWith('Глубина')), true, 'глубины нет в шапке');
    assert.equal(rows.some((r) => r.startsWith('Код ответа')), true, 'кода ответа нет в шапке');
    assert.equal(env.doc.title, 'Большая статья');
});

test('the original link points at the page the collector fetched', async () => {
    const env = await open();
    const original = root(env).querySelector('.pageview__original');
    assert.equal(original.getAttribute('href'), 'https://example.test/article/42');
    assert.equal(textOf(original), 'Открыть оригинал');
});

// ------------------------------------------------------------- the body

test('the text is split into paragraphs', async () => {
    const env = await open();
    const paras = byClass(section(env, 'Текст'), 'pageview__para').map(textOf);
    assert.deepEqual(paras, ['Первый абзац.', 'Второй абзац.']);
});

test('an empty text says so instead of drawing an empty section', async () => {
    const env = await open({ record: detail({ text: '' }) });
    assert.equal(textOf(section(env, 'Текст').querySelector('.pageview__empty')), 'Текст не извлечён');
});

test('the headings are listed in their own section', async () => {
    const env = await open();
    const headings = byClass(section(env, 'Подзаголовки'), 'pageview__heading').map(textOf);
    assert.deepEqual(headings, ['Раздел первый', 'Раздел второй']);
});

test('links become anchors and anything but http(s) is dropped', async () => {
    // The record is content from a third-party page: a `javascript:` href that
    // the client turned into an anchor would turn the reader into a vector.
    const env = await open();
    const anchors = byClass(section(env, 'Ссылки'), 'pageview__link');
    assert.equal(anchors.length, 1, 'опасная ссылка всё-таки отрисована');
    assert.equal(anchors[0].getAttribute('href'), 'https://example.test/next');
    assert.equal(textOf(anchors[0]), 'Дальше');
    const html = anchors.map((a) => a.getAttribute('href')).join(' ');
    assert.equal(/javascript:/i.test(html), false);
});

test('images are listed as links and only safe urls survive', async () => {
    const env = await open();
    const images = byClass(section(env, 'Изображения'), 'pageview__img');
    assert.equal(images.length, 1, 'опасный адрес картинки отрисован');
    assert.equal(images[0].getAttribute('href'), 'https://example.test/pic.png');
    assert.equal(textOf(images[0]), 'https://example.test/pic.png');
});

test('sections with no data are omitted', async () => {
    const env = await open({
        record: detail({ headings: [], links: [], images: [], description: null }),
    });
    assert.deepEqual(sectionTitles(env), ['Текст']);
    assert.equal(meta(env).some((r) => r.startsWith('Язык')), true, 'язык не пропал вместе с пустыми разделами');
});

test('a record with a collector error shows that error', async () => {
    const env = await open({ record: detail({ error: 'HTTP 500' }) });
    assert.equal(textOf(root(env).querySelector('.pageview__error')), 'HTTP 500');
});

// ---------------------------------------------------------------- states

test('an unknown page shows the not-found state and links back to the list', async () => {
    const env = await open({ status: 404 });
    const state = byClass(root(env), 'state')[0];
    assert.equal(textOf(state.querySelector('.state__title')), 'Страница не найдена');
    const back = state.querySelector('a');
    assert.equal(back.getAttribute('href'), '/pages.html');
    assert.equal(byClass(root(env), 'pageview__title').length, 0);
});

test('a failed load shows an error and a retry asks again', async () => {
    const env = await open({ status: 500 });
    assert.equal(textOf(byClass(root(env), 'state__title')[0]), 'Не удалось загрузить страницу');
    const before = env.log.countOf('/api/pages/42');
    const retry = byClass(root(env), 'btn')[0];
    assert.equal(textOf(retry), 'Повторить');
    retry.fire('click');
    await env.settle();
    assert.equal(env.log.countOf('/api/pages/42'), before + 1, 'повтор не запросил страницу');
});

test('an address without an id shows the not-found state without a request', async () => {
    const env = await open({ path: '/page' });
    assert.equal(byClass(root(env), 'state__title').map(textOf)[0], 'Страница не найдена');
    assert.equal(env.log.countOf('/api/pages'), 0, 'без id ушёл запрос');
});
