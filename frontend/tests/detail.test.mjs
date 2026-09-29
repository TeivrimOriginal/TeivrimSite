/* ==========================================================================
   Behaviour of the detail page: frontend/static/detail.js.
   --------------------------------------------------------------------------
   The page with the most sections, and therefore the most places for a field
   to be read under a name the API does not use. Two of those have already been
   real bugs on this project — the cast parser reading the raw Kitsu shape, and
   the external-link kind read as `kind` when the wire calls it `type` — and both
   were found by reading source rather than by running it. These tests run the
   page instead, over a full record, and look at what comes out.
   ========================================================================== */

import { test } from 'node:test';
import assert from 'node:assert/strict';
import { createEnv, textOf, byClass, selectedText } from './env.mjs';

// ---------------------------------------------------------------- fixtures

/** One anime with every field the page reads, so a missing section is a choice. */
function full(overrides) {
    return Object.assign(
        {
            uid: 'al:16498',
            ids: { anilist: 16498, mal: 16498, shikimori: 31365, kitsu: 1376 },
            title_romaji: 'Shingeki no Kyojin',
            title_english: 'Attack on Titan',
            title_native: '進撃の巨人',
            title_russian: 'Вторжение титанов',
            synonyms: ['Shingeki no Kyojin', '進撃の巨人'],
            format: 'TV',
            status: 'FINISHED',
            description: 'A young man eats a Titan.',
            description_ru: 'Юноша ест титана.',
            duration: 24,
            episodes: 25,
            chapters: null,
            volumes: null,
            country: 'Japan',
            is_adult: false,
            is_licensed: true,
            season: 'spring',
            season_year: 2013,
            start_date: '2013-04-07',
            end_date: '2013-09-29',
            score: 84,
            score_source: 'AniList',
            mean_score: 84,
            popularity: 140000,
            favourites: 3000,
            trending: 120,
            rating_count: 900000,
            cover_small: 'https://s4.anilist.co/s.jpg',
            cover_medium: 'https://s4.anilist.co/m.jpg',
            cover_large: 'https://s4.anilist.co/l.jpg',
            cover_color: '#123456',
            banner: 'https://s4.anilist.co/banner.jpg',
            trailer: { site: 'youtube', id: 'x', url: 'https://youtu.be/x', thumbnail: 'https://img.youtube.com/x.jpg' },
            genres: [{ id: 1, slug: 'action', name: 'Action', name_ru: 'Боевик' }],
            tags: [
                { name: 'Military', rank: 85, spoiler: false },
                { name: 'Спойлер', rank: null, spoiler: true },
            ],
            studios: [{ name: 'Wit Studio', name_ru: 'Студия Вит' }],
            producers: [{ name: 'Production I.G', name_ru: null }],
            licensors: [{ name: 'Netflix', name_ru: null }],
            relations: [
                { relation: 'SEQUEL', uid: 'al:20000', title: 'Season 2', cover: 'https://s4.anilist.co/r.jpg', format: 'TV' },
            ],
            external_links: [
                { site: 'Official', url: 'https://example.test/aot', type: 'official' },
                { site: 'Wiki', url: 'https://example.test/wiki', type: null },
            ],
            streaming: [{ site: 'Netflix', url: 'https://example.test/watch', title: 'Season 1', thumbnail: null }],
            recommendations: [{ uid: 'al:30000', title: 'Similar', cover: null, rating: 90, format: 'TV' }],
            characters: [
                { name: 'Эрен Йегер', image: 'https://s4.anilist.co/e.jpg', role: 'Главный герой', voice_actor: 'Мария Иwakami'.replace('Иwakami', 'Иваками') },
            ],
            staff: [{ name: 'Хисару Кавасаки', image: null, positions: ['Режиссёр', 'Сценарист'] }],
            library: null,
            updated_at: 1,
        },
        overrides || {},
    );
}

const EMPTY = {
    uid: 'al:1',
    ids: {},
    synonyms: [],
    genres: [],
    tags: [],
    studios: [],
    producers: [],
    licensors: [],
    relations: [],
    external_links: [],
    streaming: [],
    recommendations: [],
    characters: [],
    staff: [],
    library: null,
};

async function open({ record = full(), status = 200, signedIn = false, path = '/anime/al%3A16498' } = {}) {
    const env = createEnv({ url: 'https://x.test' + path });
    if (signedIn) env.storage.setItem('anime.token', 'tok');
    env.log
        .on('/api/auth/me', { body: { id: 1, username: 'u', email: null, created_at: 1 } })
        .on('/api/anime', { status, body: status === 200 ? record : { error: { code: 'not_found', message: 'нет' } } });
    env.load('static/app.js');
    env.load('static/detail.js');
    await env.settle();
    return env;
}

const root = (env) => env.node('#root');
const sections = (env) => byClass(root(env), 'section').map((s) => textOf(s.querySelector('.section__title')));
const section = (env, title) => byClass(root(env), 'section').find((s) => textOf(s.querySelector('.section__title')) === title);
const infoRows = (env) => byClass(section(env, 'Информация'), 'info-table')[0].children;

// ------------------------------------------------------------- the address

test('a uid carrying path separators stays inside one path segment', async () => {
    // A hand-edited bookmark, and the one shape that could turn a read into a
    // request somewhere else on the server: the uid is decoded from the address
    // and re-encoded into the API path, so a `/` inside it has to come back out
    // as `%2F` rather than as a separator.
    const env = await open({ path: '/anime/al%3A1%2F..%2Fhealthz' });
    const asked = env.log.lastOf('/api/anime/');
    assert.equal(asked, '/api/anime/al%3A1%2F..%2Fhealthz');
    assert.equal(env.log.countOf('/healthz'), 0, 'uid вышел за пределы сегмента');
});

test('the uid is decoded, looked up and re-encoded exactly once', async () => {
    // `al:16498` is the whole uid; a client that encoded or decoded it twice
    // would ask for `al%3Aal%3A16498` and get a 404 for a title that exists.
    const env = await open();
    const asked = env.log.lastOf('/api/anime/');
    assert.ok(asked, 'детальная страница не запрошена');
    assert.equal(asked, '/api/anime/al%3A16498');
    assert.equal(env.log.countOf('%253A'), 0, 'uid закодирован дважды: ' + asked);
});

test('the browser title and the heading prefer the russian title', async () => {
    const env = await open();
    assert.equal(textOf(root(env).querySelector('.detail__title')), 'Вторжение титанов');
    assert.equal(env.doc.title, 'Вторжение титанов');
    assert.equal(env.node('meta[property="og:title"]').getAttribute('content'), 'Вторжение титанов');
});

test('the heading falls back through the other titles', async () => {
    const env = await open({ record: full({ title_russian: null, title_romaji: 'Shingeki' }) });
    assert.equal(textOf(root(env).querySelector('.detail__title')), 'Shingeki');
});

test('the title shown as the heading is not repeated in the alternates', async () => {
    const env = await open();
    const alts = byClass(root(env), 'detail__alt').map(textOf);
    assert.ok(!alts.some((a) => a.includes('Вторжение титанов')), 'заголовок продублирован: ' + JSON.stringify(alts));
    assert.ok(alts.some((a) => a.startsWith('JP:')), 'японское название не показано');
    assert.ok(alts.some((a) => a.startsWith('EN:')), 'английское название не показано');
});

// -------------------------------------------------------------- the blocks

test('every section with data in the record is rendered', async () => {
    const env = await open();
    const want = [
        'Описание',
        'Жанры',
        'Студии',
        'Продюсеры',
        'Лицензиары',
        'Синонимы',
        'Теги',
        'Персонажи и озвучка',
        'Создатели',
        'Трейлер',
        'Похожее',
        'Связанные работы',
        'Информация',
        'Внешние ссылки',
        'Смотреть онлайн',
    ];
    const got = sections(env);
    for (const title of want) {
        assert.ok(got.includes(title), 'нет секции «' + title + '» в ' + JSON.stringify(got));
    }
});

test('a record with nothing in it renders no empty sections at all', async () => {
    // An empty "Genres" heading over an empty list is noise; the sections that
    // always have content are kept.
    const env = await open({ record: { ...EMPTY, title_romaji: 'Bare' } });
    const got = sections(env);
    for (const title of [
        'Жанры',
        'Теги',
        'Студии',
        'Создатели',
        'Похожее',
        'Связанные работы',
        'Внешние ссылки',
        'Смотреть онлайн',
        'Синонимы',
    ]) {
        assert.ok(!got.includes(title), 'пустая секция «' + title + '» отрисована');
    }
    assert.ok(got.includes('Информация'), 'таблица нужна всегда');
});

test('the cast shows the role and the voice actor', async () => {
    // The regression this file exists for: `parse_people` used to read the raw
    // Kitsu shape, found no name in any row and dropped the whole section.
    const env = await open();
    const people = byClass(section(env, 'Персонажи и озвучка'), 'person');
    assert.equal(people.length, 1);
    const text = textOf(people[0]);
    assert.ok(text.includes('Эрен Йегер'), text);
    assert.ok(text.includes('Главный герой'), 'роль не показана: ' + text);
    assert.ok(text.includes('Мария Иваками'), 'озвучка не показана: ' + text);
});

test('the staff shows the positions instead of a role', async () => {
    const env = await open();
    const people = byClass(section(env, 'Создатели'), 'person');
    assert.equal(people.length, 1);
    const text = textOf(people[0]);
    assert.ok(text.includes('Хисару Кавасаки'), text);
    assert.ok(text.includes('Режиссёр, Сценарист'), 'должности не показаны: ' + text);
    assert.ok(!text.includes('Озвучка'), 'у создателя не должно быть поля озвучки');
});

test('the cast is capped and the overflow is not drawn twice', async () => {
    const many = Array.from({ length: 60 }, (_, i) => ({ name: 'Person ' + i, image: null, role: null, voice_actor: null }));
    const env = await open({ record: full({ characters: many, staff: [] }) });
    assert.equal(byClass(section(env, 'Персонажи и озвучка'), 'person').length, 40);
});

// -------------------------------------------------------------- the id row

test('the id row links to every source the record names', async () => {
    // The regression: the number used to be recovered from the label with
    // `slice(0, 3)`, which is right for Shikimori and Kitsu and gives `ani` and
    // `mya` for the two a reader wants most.
    const env = await open();
    const idRow = infoRows(env).find((tr) => textOf(tr.children[0]) === 'ID');
    assert.ok(idRow, 'строки с ID нет');
    // Each source is a span holding a separator and the link, so the span is
    // split rather than read whole.
    const cells = idRow.children[1].children;
    const label = (span) => textOf(span).replace(/^\s*·\s*/, '');
    const link = (span) => span.children.find((c) => c.getAttribute('href'));
    assert.deepEqual(cells.map(label), [
        'AniList 16498',
        'MyAnimeList 16498',
        'Shikimori 31365',
        'Kitsu 1376',
    ]);
    assert.deepEqual(cells.map((s) => link(s).getAttribute('href')), [
        'https://anilist.co/anime/16498',
        'https://myanimelist.net/anime/16498',
        'https://shikimori.one/animes/31365/',
        'https://kitsu.app/anime/1376',
    ]);
});

test('a source the record does not name is left out of the id row', async () => {
    const env = await open({ record: full({ ids: { anilist: 1 } }) });
    const idRow = infoRows(env).find((tr) => textOf(tr.children[0]) === 'ID');
    assert.deepEqual(idRow.children[1].children.map(textOf), ['AniList 1']);
});

// -------------------------------------------------------- external links

test('an external link is labelled with the field the wire calls type', async () => {
    // The regression: the struct field is `kind`, renamed on serialisation, and
    // the page read `l.kind` — so the type of every link was silently dropped.
    const env = await open();
    const links = byClass(section(env, 'Внешние ссылки'), 'tag').map(textOf);
    assert.deepEqual(links, ['Official · official', 'Wiki']);
});

test('every outbound link opens safely', async () => {
    const env = await open();
    const all = [];
    const walk = (node) => {
        for (const c of node.childNodes || []) {
            const href = c.getAttribute && c.getAttribute('href');
            if (href) all.push(c);
            walk(c);
        }
    };
    walk(root(env));
    const external = all.filter((a) => /^https?:/.test(a.getAttribute('href')));
    assert.ok(external.length >= 4, 'внешних ссылок на странице нет');
    for (const a of external) {
        assert.equal(a.getAttribute('target'), '_blank', a.getAttribute('href'));
        assert.equal(a.getAttribute('rel'), 'noopener noreferrer', a.getAttribute('href'));
    }
    // A link to another page of this site must stay in the tab.
    const internal = all.filter((a) => a.getAttribute('href').startsWith('/anime/'));
    assert.ok(internal.length > 0, 'нет ссылок на другие аниме');
    for (const a of internal) {
        assert.equal(a.getAttribute('target'), null, 'внутренняя ссылка открывается в новой вкладке');
    }
});

test('the trailer is offered both as a button and as a poster', async () => {
    const env = await open();
    const hrefs = [];
    const walk = (node) => {
        for (const c of node.childNodes || []) {
            if (c.getAttribute && c.getAttribute('href')) hrefs.push(c.getAttribute('href'));
            walk(c);
        }
    };
    walk(root(env));
    assert.equal(hrefs.filter((h) => h === 'https://youtu.be/x').length, 2);
    const poster = byClass(section(env, 'Трейлер'), 'trailer')[0];
    assert.equal(poster.getAttribute('href'), 'https://youtu.be/x');
    assert.equal(byClass(poster, 'trailer__play').length, 1, 'нет значка воспроизведения');
});

// ------------------------------------------------------------- the numbers

test('the numbers are shown with thousands separators', async () => {
    const env = await open();
    // `toLocaleString` picks a separator per runtime, so both sides are
    // normalised to a plain space before being compared.
    const norm = (s) => String(s).replace(/[\s\u00a0\u202f]/g, ' ');
    const group = (n) => norm(new Intl.NumberFormat('ru-RU').format(n));
    const row = (label) => {
        const tr = infoRows(env).find((x) => textOf(x.children[0]) === label);
        return tr ? norm(textOf(tr.children[1])) : null;
    };
    assert.equal(row('Оценок'), group(900000));
    assert.equal(row('Популярность'), group(140000));
    assert.equal(row('В избранном'), group(3000));
});

test('the score names the source it came from', async () => {
    const env = await open();
    const tr = infoRows(env).find((x) => textOf(x.children[0]) === 'Оценка');
    // The source is set in a dimmed span, which this DOM keeps as markup.
    const cell = textOf(tr.children[1]);
    assert.ok(cell.startsWith('84'), cell);
    assert.ok(cell.includes('(AniList)'), 'источник оценки не назван: ' + cell);
});

test('a score with no source is not followed by empty brackets', async () => {
    const env = await open({ record: full({ score_source: null }) });
    const tr = infoRows(env).find((x) => textOf(x.children[0]) === 'Оценка');
    assert.equal(textOf(tr.children[1]), '84');
});

test('a novel reports its chapters and volumes under their own labels', async () => {
    // All three used to share the label "Episodes", so a light novel claimed to
    // have 150 episodes.
    const env = await open({
        record: full({ format: 'Novel', episodes: null, chapters: 150, volumes: 9 }),
    });
    const labels = infoRows(env).map((tr) => textOf(tr.children[0]));
    assert.ok(labels.includes('Главы'), labels.join(' / '));
    assert.ok(labels.includes('Тома'), labels.join(' / '));
    const chapters = infoRows(env).find((tr) => textOf(tr.children[0]) === 'Главы');
    assert.equal(textOf(chapters.children[1]), '150');
    assert.equal(labels.filter((l) => l === 'Главы').length, 1, 'строка глав продублирована');
});

test('an air date is shown dotted whatever its precision', async () => {
    const env = await open({ record: full({ start_date: '2013-04', end_date: null }) });
    const aired = infoRows(env).find((tr) => textOf(tr.children[0]) === 'Дата выхода');
    assert.equal(textOf(aired.children[1]), '2013.04');
    const ended = infoRows(env).find((tr) => textOf(tr.children[0]) === 'Дата окончания');
    assert.equal(ended, undefined, 'пустая дата не должна давать строку');
});

test('the source status is translated rather than shown as an enum', async () => {
    const env = await open();
    const tr = infoRows(env).find((x) => textOf(x.children[0]) === 'Статус');
    assert.equal(textOf(tr.children[1]), 'Завершено');
});

test('a season is translated and carries its year', async () => {
    const env = await open();
    const tr = infoRows(env).find((x) => textOf(x.children[0]) === 'Сезон');
    assert.equal(textOf(tr.children[1]), 'Весна 2013');
});

test('a description is inserted as text, never as markup', async () => {
    const env = await open({
        record: full({ description_ru: '<img src=x onerror=alert(1)>', description: null }),
    });
    const desc = byClass(section(env, 'Описание'), 'desc')[0];
    assert.equal(textOf(desc), '<img src=x onerror=alert(1)>');
    assert.equal(desc.children.length, 0, 'описание вставлено как разметка');
    assert.equal(desc.innerHTML, '', 'в описание попал HTML');
});

test('a banner url cannot break out of the style attribute', async () => {
    // The url is dropped into `url("…")` by hand, so a quote in it would end
    // the string and let the rest become a second declaration.
    const env = await open({ record: full({ banner: 'https://s4.anilist.co/a.jpg");background:url(evil' }) });
    const style = env.node('#banner').style.backgroundImage;
    assert.ok(style.includes('%22'), 'кавычка не закодирована: ' + style);
    // Exactly the two quotes the script adds itself, and none from the url.
    assert.equal((style.match(/"/g) || []).length, 2, style);
});

test('an 18+ record is marked in the pills', async () => {
    const env = await open({ record: full({ is_adult: true }) });
    const pills = byClass(root(env), 'pill').map(textOf);
    assert.ok(pills.includes('18+'), pills.join(' / '));
    assert.ok(pills.includes('Весна 2013'), 'сезон не показан в пилюлях');
    assert.ok(pills.includes('TV'), 'формат не показан');
    assert.ok(pills.includes('24 мин/эп'), 'длительность не показана');
});

// ---------------------------------------------------------------- library

test('with no session the list button sends the reader to the catalogue', async () => {
    const env = await open();
    byClass(root(env), 'btn')[0].fire('click');
    await env.settle();
    assert.equal(env.location.pathname, '/');
    assert.equal(env.log.countOf('/api/favorites'), 0, 'запись без входа');
});

test('the list dialog offers exactly the statuses the api accepts', async () => {
    const env = await open({ signedIn: true });
    byClass(root(env), 'btn')[0].fire('click');
    await env.settle();
    const modal = byClass(env.doc.body, 'modal')[0];
    const options = modal.querySelectorAll('select')[0].children.map((o) => o.value);
    assert.deepEqual(options, ['watching', 'planned', 'completed', 'dropped', 'paused']);
});

test('the dialog is prefilled from the stored row', async () => {
    const env = await open({
        signedIn: true,
        record: full({
            library: { uid: 'al:16498', status: 'completed', is_favorite: true, score: 9, progress: 25, episodes: 25, notes: 'хорошо', updated_at: 2 },
        }),
    });
    assert.ok(byClass(root(env), 'btn')[0].textContent === 'Убрать из списка', 'кнопка не отражает избранное');
    byClass(root(env), 'btn')[0].fire('click');
    await env.settle();
    const modal = byClass(env.doc.body, 'modal')[0];
    assert.equal(selectedText(modal.querySelectorAll('select')[0]), 'Просмотрено');
    const numbers = modal.querySelectorAll('input').filter((i) => i.getAttribute('type') === 'number');
    assert.equal(numbers[0].value, '9');
    assert.equal(numbers[1].value, '25');
    const notes = modal.querySelectorAll('textarea')[0];
    assert.equal(notes.value, 'хорошо');
});

test('a stored status the table does not know is shown rather than silently changed', async () => {
    // The dropdown would otherwise sit on its first option and the next save
    // would quietly turn `on-hold` into `watching`.
    const env = await open({
        signedIn: true,
        record: full({ library: { uid: 'al:1', status: 'on-hold', is_favorite: false, score: null, progress: null, episodes: null, notes: null, updated_at: 2 } }),
    });
    byClass(root(env), 'btn')[0].fire('click');
    await env.settle();
    const select = byClass(env.doc.body, 'modal')[0].querySelectorAll('select')[0];
    assert.equal(select.value, 'on-hold');
    assert.equal(selectedText(select), 'on-hold');
});

test('saving writes the whole row and the button follows the answer', async () => {
    const env = await open({ signedIn: true });
    env.log.on('/api/favorites', {
        body: { uid: 'al:16498', status: 'watching', is_favorite: true, score: 7, progress: 4, episodes: 25, notes: null, updated_at: 3 },
    });
    const button = byClass(root(env), 'btn')[0];
    assert.equal(button.textContent, 'В список');
    button.fire('click');
    await env.settle();

    const modal = byClass(env.doc.body, 'modal')[0];
    const select = modal.querySelectorAll('select')[0];
    select.value = 'watching';
    const numbers = modal.querySelectorAll('input').filter((i) => i.getAttribute('type') === 'number');
    numbers[0].value = '7';
    numbers[1].value = '4';
    modal.querySelectorAll('input').filter((i) => i.getAttribute('type') === 'checkbox')[0].checked = true;
    modal.querySelectorAll('textarea')[0].value = '  заметка  ';

    byClass(modal, 'btn').find((b) => textOf(b) === 'Сохранить').fire('click');
    await env.settle();

    const post = env.log.requests.find((r) => r.method === 'POST' && r.url === '/api/favorites');
    assert.ok(post, 'строка не сохранена');
    assert.deepEqual(JSON.parse(post.options.body), {
        uid: 'al:16498',
        status: 'watching',
        is_favorite: true,
        score: 7,
        progress: 4,
        notes: 'заметка',
    });
    assert.equal(button.textContent, 'Убрать из списка', 'кнопка не перерисовалась');
    assert.equal(byClass(env.doc.body, 'modal').length, 0, 'окно не закрылось');
});

test('an empty score is sent as null so the stored one is cleared', async () => {
    // `null` and "absent" mean different things to the API, and the dialog
    // always sends both.
    const env = await open({ signedIn: true });
    env.log.on('/api/favorites', {
        body: { uid: 'al:16498', status: 'planned', is_favorite: false, score: null, progress: null, episodes: 25, notes: null, updated_at: 3 },
    });
    byClass(root(env), 'btn')[0].fire('click');
    await env.settle();
    byClass(byClass(env.doc.body, 'modal')[0], 'btn').find((b) => textOf(b) === 'Сохранить').fire('click');
    await env.settle();
    const post = env.log.requests.find((r) => r.method === 'POST' && r.url === '/api/favorites');
    assert.equal(JSON.parse(post.options.body).score, null);
    assert.equal(JSON.parse(post.options.body).notes, null);
});

test('a rejected save is shown in the dialog and it stays open', async () => {
    const env = await open({ signedIn: true });
    env.log.on('/api/favorites', { status: 400, body: { error: { code: 'bad', message: 'оценка вне диапазона' } } });
    byClass(root(env), 'btn')[0].fire('click');
    await env.settle();
    byClass(byClass(env.doc.body, 'modal')[0], 'btn').find((b) => textOf(b) === 'Сохранить').fire('click');
    await env.settle();
    const modal = byClass(env.doc.body, 'modal')[0];
    assert.ok(modal, 'окно закрылось при ошибке');
    const err = byClass(modal, 'modal__error')[0];
    assert.equal(err.hidden, false);
    assert.equal(textOf(err), 'оценка вне диапазона');
});

test('escape closes the dialog', async () => {
    const env = await open({ signedIn: true });
    byClass(root(env), 'btn')[0].fire('click');
    await env.settle();
    assert.equal(byClass(env.doc.body, 'modal').length, 1);
    env.doc.dispatchEvent({ type: 'keydown', key: 'Escape' });
    assert.equal(byClass(env.doc.body, 'modal').length, 0, 'Escape не закрыл окно');
});

// ------------------------------------------------------------------ errors

test('a missing title says not found and offers the way home', async () => {
    const env = await open({ status: 404 });
    const titles = byClass(env.doc.body, 'state__title');
    assert.equal(textOf(titles[0]), 'Аниме не найдено');
    const home = byClass(env.doc.body, 'btn').find((b) => b.getAttribute('href') === '/');
    assert.ok(home, 'нет ссылки на каталог');
});

test('a server error says so instead of claiming the title does not exist', async () => {
    const env = await open({ status: 500 });
    const titles = byClass(env.doc.body, 'state__title');
    assert.equal(textOf(titles[0]), 'Не удалось загрузить');
    assert.ok(byClass(env.doc.body, 'state__hint').length, 'нет пояснения');
});

test('switching the language repaints the loaded page', async () => {
    const env = await open();
    assert.equal(textOf(root(env).querySelector('.detail__title')), 'Вторжение титанов');
    env.sandbox.App.I18n.setLang('en');
    await env.settle();
    assert.equal(textOf(root(env).querySelector('.detail__title')), 'Attack on Titan');
    const got = sections(env);
    assert.ok(got.includes('Information'), 'английские заголовки секций не применены: ' + JSON.stringify(got));
    // The record is reused, not re-fetched: the id and the cover stay put.
    assert.equal(env.log.countOf('/api/anime/al%3A16498'), 1);
});
