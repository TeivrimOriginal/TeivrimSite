/* ==========================================================================
   Behaviour of the collector console: frontend/static/collector.js.
   --------------------------------------------------------------------------
   The screen reads `GET /api/pages/status` and draws counters, the running
   flag and the queue, then posts to `/api/pages/collect` and `/api/pages/abort`
   with the `X-Admin-Token` the operator typed. The tests drive that through
   the shared env and look at both the rendered text and the requests sent.
   ========================================================================== */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createEnv, textOf, byClass } from './env.mjs';

// ---------------------------------------------------------------- fixtures

function statusBody(overrides) {
    return Object.assign({
        stats: {
            pages: 12,
            hosts: 3,
            queued: 2,
            in_flight: 0,
            failed: 1,
            last_fetched_at: 1_700_000_000,
        },
        queue: [
            { id: 1, url: 'https://example.test/a', depth: 0, attempts: 0, last_error: null },
            { id: 2, url: 'https://example.test/b', depth: 1, attempts: 2, last_error: 'HTTP 500' },
        ],
        running: true,
        limits: { max_pages: 200, max_depth: 2, allowed_hosts: ['example.test'] },
    }, overrides || {});
}

async function open({ payload = statusBody(), statusCode = 200, collectReply, abortReply } = {}) {
    const env = createEnv({ url: 'https://x.test/collector.html' });
    env.log
        .on('/api/pages/status', {
            status: statusCode,
            body: statusCode === 200 ? payload : { error: { code: 'boom', message: 'down' } },
        })
        .on('/api/pages/collect', collectReply || { body: { queued: 2, started: true } })
        .on('/api/pages/abort', abortReply || { body: { aborting: true } });
    env.load('static/app.js');
    env.load('static/collector.js');
    await env.settle();
    return env;
}

const statsBox = (env) => env.node('#collector-stats');
const queueBox = (env) => env.node('#collector-queue');
const statusBox = (env) => env.node('#collector-status');
const resultBox = (env) => env.node('#collector-result');
const runningBox = (env) => env.node('#collector-running');

const stats = (env) => byClass(statsBox(env), 'collector__stat').map((s) => ({
    label: textOf(s.querySelector('.collector__stat-label')),
    value: textOf(s.querySelector('.collector__stat-value')),
}));
const statValue = (env, label) => {
    const row = stats(env).find((r) => r.label === label);
    return row ? row.value : '';
};

const lastPost = (env, part) => env.log.requests
    .filter((r) => r.url.includes(part) && r.method === 'POST')
    .pop();

// ------------------------------------------------------------- the status

test('the status is requested on open and the counters are rendered', async () => {
    const env = await open();
    assert.equal(env.log.countOf('/api/pages/status'), 1);
    assert.equal(statValue(env, 'Страниц'), '12');
    assert.equal(statValue(env, 'Хостов'), '3');
    assert.equal(statValue(env, 'В очереди'), '2');
    assert.equal(statValue(env, 'В работе'), '0');
    assert.equal(statValue(env, 'С ошибкой'), '1');
    assert.notEqual(statValue(env, 'Последний сбор'), '', 'дата последнего сбора не показана');
    assert.equal(statusBox(env).hidden, true, 'сообщение о загрузке не скрыто после успеха');
});

test('a running pass is labelled and the queue rows are shown', async () => {
    const env = await open();
    assert.equal(textOf(runningBox(env)), 'Идёт проход');
    assert.equal(runningBox(env).className.includes('is-running'), true);
    const rows = byClass(queueBox(env), 'collector__queue-row');
    assert.equal(rows.length, 2);
    assert.equal(textOf(rows[0].querySelector('.collector__queue-url')), 'https://example.test/a');
    assert.equal(textOf(rows[1].querySelector('.collector__queue-error')), 'HTTP 500');
});

test('an idle collector with an empty queue says so', async () => {
    const env = await open({ payload: statusBody({ running: false, queue: [] }) });
    assert.equal(textOf(runningBox(env)), 'Проход не идёт');
    assert.equal(runningBox(env).className.includes('is-running'), false);
    assert.equal(textOf(queueBox(env).querySelector('.collector__empty')), 'Очередь пуста');
});

test('a failed status load reports the error', async () => {
    const env = await open({ statusCode: 500 });
    assert.equal(statusBox(env).hidden, false, 'сообщение об ошибке скрыто');
    assert.equal(statusBox(env).className.includes('is-error'), true);
    assert.equal(textOf(statusBox(env)), 'Не удалось загрузить состояние');
});

// -------------------------------------------------------------- the form

test('collecting posts the addresses with the admin token and reloads the status', async () => {
    const env = await open();
    const before = env.log.countOf('/api/pages/status');
    env.node('#collector-urls').value = 'https://a.example/1\nhttps://a.example/2\n\n';
    env.node('#collector-token').value = 'secret';
    env.node('#collector-submit').fire('click');
    await env.settle();

    const req = lastPost(env, '/api/pages/collect');
    assert.ok(req, 'запрос сбора не отправлен');
    assert.equal(req.options.headers['X-Admin-Token'], 'secret');
    assert.deepEqual(JSON.parse(req.options.body), { urls: ['https://a.example/1', 'https://a.example/2'] });
    assert.equal(textOf(resultBox(env)), 'Поставлено в очередь: 2');
    assert.equal(env.log.countOf('/api/pages/status'), before + 1, 'статус не перечитан');
});

test('a blank token or an empty address list never reaches the server', async () => {
    const env = await open();
    env.node('#collector-urls').value = 'https://a.example/1';
    env.node('#collector-submit').fire('click');
    await env.settle();
    assert.equal(env.log.countOf('/api/pages/collect'), 0, 'запрос ушёл без токена');
    assert.equal(textOf(resultBox(env)), 'Введите admin-токен');

    env.node('#collector-token').value = 'secret';
    env.node('#collector-urls').value = '  \n  ';
    env.node('#collector-submit').fire('click');
    await env.settle();
    assert.equal(env.log.countOf('/api/pages/collect'), 0, 'запрос ушёл без адресов');
    assert.equal(textOf(resultBox(env)), 'Введите хотя бы один адрес');
});

test('a rejected collect shows the server message', async () => {
    const env = await open({
        collectReply: {
            status: 403,
            body: { error: { code: 'forbidden', message: 'Для запуска сбора нужен X-Admin-Token' } },
        },
    });
    env.node('#collector-urls').value = 'https://a.example/1';
    env.node('#collector-token').value = 'wrong';
    env.node('#collector-submit').fire('click');
    await env.settle();
    assert.equal(resultBox(env).className.includes('is-error'), true);
    assert.equal(
        textOf(resultBox(env)).includes('Для запуска сбора нужен X-Admin-Token'),
        true,
        'сообщение сервера потерялось',
    );
});

// ------------------------------------------------------------ the abort

test('abort posts the token and reports the pass stopped', async () => {
    const env = await open();
    env.node('#collector-token').value = 'secret';
    env.node('#collector-abort').fire('click');
    await env.settle();
    const req = lastPost(env, '/api/pages/abort');
    assert.ok(req, 'запрос остановки не отправлен');
    assert.equal(req.options.headers['X-Admin-Token'], 'secret');
    assert.equal(textOf(resultBox(env)), 'Проход остановлен');
});

test('abort without a token is refused locally', async () => {
    const env = await open();
    env.node('#collector-abort').fire('click');
    await env.settle();
    assert.equal(env.log.countOf('/api/pages/abort'), 0, 'запрос ушёл без токена');
    assert.equal(textOf(resultBox(env)), 'Введите admin-токен');
});

test('refresh asks for the status again', async () => {
    const env = await open();
    const before = env.log.countOf('/api/pages/status');
    env.node('#collector-refresh').fire('click');
    await env.settle();
    assert.equal(env.log.countOf('/api/pages/status'), before + 1);
});
