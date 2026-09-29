/* ==========================================================================
   Tests for the test environment.
   --------------------------------------------------------------------------
   120 other tests rest on this file, and none of them check it. That is the
   shape of a helper that rots quietly: if `querySelector` starts returning a
   fresh empty node for every selector, or `textContent` stops reading through
   to children, then every assertion above it either fails loudly or — much
   worse — passes because both sides saw the same empty thing.

   So the properties the other suites depend on are asserted here, against the
   environment itself, with no frontend script involved.
   ========================================================================== */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createEnv, readFrontend, settle, textOf, byClass, selectedText, FetchLog, El } from './env.mjs';

// ------------------------------------------------------------- the sources

test('the harness reads the real frontend, not a fixture', () => {
    // A harness pointed at the wrong directory would build a whole environment
    // in which no script exists, and the loading test would fail — but not with
    // anything that names the path.
    const app = readFrontend('static/app.js');
    assert.ok(app.includes('global.App = {'), 'app.js прочитан не полностью');
    assert.ok(readFrontend('static/catalog.js').includes('const SORTS'), 'catalog.js');
    assert.ok(readFrontend('static/detail.js').includes('const STATUS_OPTIONS'), 'detail.js');
    assert.throws(() => readFrontend('static/nope.js'));
});

// -------------------------------------------------------------- the elements

test('an element is a real tree, not a bag of fields', () => {
    const env = createEnv();
    const parent = env.doc.createElement('div');
    const child = env.doc.createElement('span');
    child.textContent = 'внутри';
    parent.appendChild(child);

    assert.equal(parent.children.length, 1, 'children пуст');
    assert.equal(parent.childNodes.length, 1);
    assert.equal(parent.textContent, 'внутри', 'textContent не читает потомков');
    assert.equal(textOf(parent), 'внутри');
    assert.equal(child.parentNode, parent, 'родитель не проставлен');

    child.remove();
    assert.equal(parent.children.length, 0, 'remove() ничего не убрал');
    assert.equal(child.parentNode, null);
});

test('assigning innerHTML empties the node and is readable back', () => {
    // The frontend empties a panel with `innerHTML = ''` and then appends to it.
    // An environment that kept the old children would accumulate every rebuild.
    const env = createEnv();
    const node = env.doc.createElement('div');
    node.appendChild(env.doc.createElement('span'));
    assert.equal(node.children.length, 1);
    node.innerHTML = '';
    assert.equal(node.children.length, 0, 'innerHTML не очистил потомков');
    node.appendChild(env.doc.createElement('span'));
    assert.equal(node.children.length, 1, 'после очистки нельзя добавлять');
    node.innerHTML = '<b>разметка</b>';
    assert.equal(node.children.length, 0, 'присвоение разметки оставило узлы');
    // The one thing this DOM cannot do is parse it, and `textOf` says so by
    // handing the raw string back rather than pretending.
    assert.equal(textOf(node), '<b>разметка</b>');
});

test('assigning textContent drops the children', () => {
    const env = createEnv();
    const node = env.doc.createElement('div');
    node.appendChild(env.doc.createElement('span'));
    node.textContent = 'новое';
    assert.equal(node.children.length, 0, 'textContent не очистил потомков');
    assert.equal(node.textContent, 'новое');
});

test('append skips nothing and appends everything', () => {
    // The real `ParentNode.append` is null-tolerant, and the frontend leans on
    // that with `cond ? el(...) : null` written inline.
    const env = createEnv();
    const node = env.doc.createElement('div');
    node.append(env.doc.createElement('span'), null, false, 'текст', undefined);
    assert.equal(node.children.length, 1, 'не-узлы должны попасть как текст');
    assert.equal(node.childNodes.length, 2, 'null и false должны быть пропущены, текст — нет');
    assert.equal(textOf(node), 'текст');
});

test('a text node stays a text node', () => {
    // Wrapping it twice is invisible until something reads the result: it comes
    // out as `[object Object]`. This is a real bug the harness had.
    const env = createEnv();
    const node = env.doc.createElement('div');
    node.appendChild(env.doc.createTextNode('привет'));
    assert.equal(node.childNodes.length, 1);
    assert.equal(textOf(node), 'привет');
});

test('attributes and properties are the same thing', () => {
    const env = createEnv();
    const el = env.doc.createElement('img');
    el.setAttribute('src', '/api/img?u=x');
    assert.equal(el.src, '/api/img?u=x', 'getAttribute не читается через свойство');
    el.src = '/api/img?u=y';
    assert.equal(el.getAttribute('src'), '/api/img?u=y', 'свойство не пишется в атрибут');

    el.setAttribute('data-i18n-ph', 'поиск');
    assert.equal(el.dataset.i18nPh, 'поиск', 'data-атрибут не стал dataset');
    el.setAttribute('id', 'x');
    assert.equal(el.id, 'x');
    el.removeAttribute('id');
    assert.equal(el.id, '');
    assert.equal(el.getAttribute('id'), null);
});

test('input.value is a string even when a number is assigned', () => {
    // The library dialog assigns the score straight out of the JSON, and the
    // payload it posts is built from this. A number here would put a bare
    // number where the API expects a string.
    const env = createEnv();
    const input = env.doc.createElement('input');
    input.value = 9;
    assert.equal(input.value, '9');
    assert.equal(typeof input.value, 'string');
    input.value = null;
    assert.equal(input.value, '');
});

test('a class list adds, removes, contains and toggles', () => {
    const el = new El('div');
    el.className = 'card is-on';
    assert.equal(el.classList.contains('is-on'), true);
    el.classList.remove('is-on');
    assert.equal(el.className, 'card', 'удаление задело соседний класс');
    el.classList.add('is-on');
    assert.equal(el.classList.contains('is-on'), true);
    assert.equal(el.classList.toggle('is-on'), false, 'toggle не переключил');
    assert.equal(el.classList.toggle('is-on'), true);
    assert.equal(el.classList.toggle('is-on', true), true, 'явный force проигнорирован');
});

// ----------------------------------------------------------------- queries

test('a selector finds what the script built, and only then a placeholder', () => {
    const env = createEnv();
    const grid = env.doc.createElement('div');
    grid.setAttribute('id', 'grid');
    env.doc.body.appendChild(grid);
    const card = env.doc.createElement('a');
    card.className = 'card';
    grid.appendChild(card);

    assert.equal(env.doc.querySelector('#grid'), grid, 'построенный узел не найден');
    assert.equal(env.doc.querySelector('.card'), card, 'поиск по классу не нашёл');
    assert.equal(grid.querySelector('.card'), card, 'поиск внутри узла не нашёл');
    // And only what is not there gets a stand-in — memoised, so the script and
    // the test are looking at the same node.
    const missing = env.doc.querySelector('#nothing');
    assert.ok(missing, 'отсутствующий узел не заменён заглушкой');
    assert.equal(env.doc.querySelector('#nothing'), missing, 'заглушка не та же самая');
    assert.equal(missing.parentNode, env.doc.body, 'заглушка вне документа');
});

test('querySelectorAll finds every match, in document order', () => {
    const env = createEnv();
    const grid = env.doc.createElement('div');
    grid.setAttribute('id', 'grid');
    env.doc.body.appendChild(grid);
    for (const name of ['a', 'b', 'a']) {
        const chip = env.doc.createElement('button');
        chip.className = 'chip';
        chip.textContent = name;
        grid.appendChild(chip);
    }
    const found = grid.querySelectorAll('.chip');
    assert.equal(found.length, 3);
    assert.deepEqual(found.map(textOf), ['a', 'b', 'a']);
    assert.deepEqual(grid.querySelectorAll('.nope'), []);
});

test('byClass walks the whole subtree and matches a whole class', () => {
    const env = createEnv();
    const root = env.doc.createElement('div');
    const a = env.doc.createElement('div');
    a.className = 'card__title';
    const b = env.doc.createElement('div');
    b.className = 'card';
    const c = env.doc.createElement('div');
    c.className = 'card is-on';
    root.append(a, b, c);
    // `card__title` and `card` are different classes; a substring match would
    // return all three and quietly break every card assertion in the suite.
    assert.deepEqual(byClass(root, 'card').map((x) => x.className), ['card', 'card is-on']);
});

test('the label of the selected option comes from that option', () => {
    const env = createEnv();
    const sel = env.doc.createElement('select');
    for (const [value, label] of [['', 'Любой'], ['watching', 'Смотрю'], ['paused', 'Пауза']]) {
        const o = env.doc.createElement('option');
        o.setAttribute('value', value);
        o.textContent = label;
        sel.appendChild(o);
    }
    sel.value = 'paused';
    assert.equal(selectedText(sel), 'Пауза');
    // A value with no option is reported as itself rather than as nothing.
    sel.value = 'on-hold';
    assert.equal(selectedText(sel), 'on-hold');
});

// ------------------------------------------------------------------ events

test('a fired event reaches every listener and reports how many', () => {
    const env = createEnv();
    const btn = env.doc.createElement('button');
    const seen = [];
    btn.addEventListener('click', (e) => seen.push(['first', e.type, e.target === btn]));
    btn.addEventListener('click', () => seen.push(['second']));
    assert.equal(btn.countListeners('click'), 2);
    assert.equal(btn.fire('click'), 2);
    assert.deepEqual(seen, [['first', 'click', true], ['second']]);

    const drop = () => seen.push('never');
    btn.addEventListener('click', drop);
    btn.removeEventListener('click', drop);
    assert.equal(btn.countListeners('click'), 2, 'removeEventListener ничего не убрал');
});

test('the listener list is snapshotted, so a removal mid-dispatch does not skip it', async () => {
    // This is what a browser does, and the frontend depends on it: the panels
    // are emptied and refilled while a click is still being delivered, and the
    // handler that tore the panel down still has to finish its work. The
    // opposite choice would mean a handler that rebuilds the list it is being
    // called from could cut itself off halfway.
    const env = createEnv();
    const node = env.doc.createElement('div');
    const seen = [];
    const second = () => seen.push('second');
    node.addEventListener('click', () => {
        seen.push('first');
        node.removeEventListener('click', second);
    });
    node.addEventListener('click', second);
    node.fire('click');
    assert.deepEqual(seen, ['first', 'second']);
    // The removal does take effect for the next event.
    node.fire('click');
    assert.deepEqual(seen, ['first', 'second', 'first'], 'удаление не подействовало на следующее событие');
});

// ------------------------------------------------------------------- fetch

test('the fetch log records every request in order and counts by substring', async () => {
    const log = new FetchLog();
    log.on('/api/anime', { body: { items: [] } });
    const fetch = log.handler();
    await fetch('/api/anime?page=1', { method: 'GET' });
    await fetch('/api/favorites?limit=48', { method: 'GET' });
    await fetch('/api/anime?page=2', { method: 'GET' });

    assert.deepEqual(log.urls, [
        '/api/anime?page=1',
        '/api/favorites?limit=48',
        '/api/anime?page=2',
    ]);
    assert.equal(log.countOf('/api/anime'), 2);
    assert.equal(log.countOf(/\/api\/anime\?page=2/), 1);
    assert.equal(log.lastOf('/api/favorites'), '/api/favorites?limit=48');
    assert.equal(log.lastOf('/api/nothing'), null);
    assert.deepEqual(log.requests[1].method, 'GET');
    log.clear();
    assert.equal(log.countOf('/api/anime'), 0);
});

test('an unrouted request is a 404, not a hang and not a crash', async () => {
    const env = createEnv();
    const res = await env.log.handler()('/api/never-registered');
    assert.equal(res.status, 404);
    assert.equal(res.ok, false);
    assert.match(res.statusText, /404/);
});

test('a later route wins over an earlier one', async () => {
    // A test that needs a different answer to the same url registers a second
    // one; if the first kept winning, the override would be silently ignored.
    const log = new FetchLog();
    log.on('/x', { body: { which: 'first' } });
    log.on('/x', { body: { which: 'second' } });
    const data = await log.handler()('/x');
    assert.equal(JSON.parse(await data.text()).which, 'second');
});

test('a dropped connection is a rejection, and the count is finite', async () => {
    const env = createEnv();
    env.log.on('/x', { body: {} });
    env.log.failNext = 1;
    await assert.rejects(() => env.log.handler()('/x'), /fetch failed/);
    // Only the first one fails; the counter is what stops every later request
    // from failing too and turning one broken route into a broken suite.
    const res = await env.log.handler()('/x');
    assert.equal(res.status, 200);
});

test('an empty 204 body is empty, not a parse error', async () => {
    const log = new FetchLog();
    log.on('/x', { status: 204, body: '' });
    const res = await log.handler()('/x');
    assert.equal(res.status, 204);
    assert.equal(await res.text(), '');
    assert.equal(res.headers.get('content-type'), null);
});

// ------------------------------------------------------------------- clock

test('timers run in order, and only when the clock reaches them', async () => {
    const env = createEnv();
    const seen = [];
    env.clock.setTimeout(() => seen.push('b'), 20);
    env.clock.setTimeout(() => seen.push('a'), 10);
    env.clock.setTimeout(() => seen.push('c'), 30);

    await env.clock.advance(5);
    assert.deepEqual(seen, [], 'таймер сработал раньше срока');
    await env.clock.advance(6);
    assert.deepEqual(seen, ['a']);
    await env.clock.advance(100);
    assert.deepEqual(seen, ['a', 'b', 'c'], 'порядок по времени, а не по регистрации');
});

test('a cleared timer never runs', async () => {
    const env = createEnv();
    let ran = false;
    const id = env.clock.setTimeout(() => {
        ran = true;
    }, 10);
    env.clock.clearTimeout(id);
    await env.clock.advance(100);
    assert.equal(ran, false, 'отменённый таймер сработал');
});

test('a timer can queue another timer and both run', async () => {
    // The frontend does this: the search box schedules its own follow-up, and a
    // clock that only takes a snapshot at `advance` time would drop the second.
    const env = createEnv();
    const seen = [];
    env.clock.setTimeout(() => {
        seen.push('outer');
        env.clock.setTimeout(() => seen.push('inner'), 5);
    }, 5);
    await env.clock.advance(5);
    assert.deepEqual(seen, ['outer']);
    await env.clock.advance(5);
    assert.deepEqual(seen, ['outer', 'inner']);
});

// ----------------------------------------------------------------- settle

test('settle drains the promise chain instead of waiting on real time', async () => {
    let done = false;
    let chain = Promise.resolve();
    for (let i = 0; i < 5; i += 1) {
        chain = chain.then(() => new Promise((r) => setImmediate(r)));
    }
    chain.then(() => {
        done = true;
    });
    assert.equal(done, false, 'цепочка разрешилась синхронно');
    await settle();
    assert.equal(done, true, 'settle не дождался цепочки');
});
