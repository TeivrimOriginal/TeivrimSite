package ru.teivrim.anime.data

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.Serializable
import kotlinx.serialization.json.Json
import okhttp3.HttpUrl.Companion.toHttpUrl
import java.net.URLEncoder

/**
 * Everything the UI needs from the network, in one place.
 *
 * Screens talk to this and never to [ApiClient] directly, so a change to the
 * wire format or the error handling lives in one file.
 */
class AnimeRepository(
    private val api: ApiClient,
    private val session: SessionStore,
) {
    val signedIn: Boolean get() = session.isSignedIn

    // ------------------------------------------------------------- catalogue

    suspend fun list(
        filter: CatalogFilter,
        page: Int,
        perPage: Int = 48,
    ): Paged<AnimeSummary> {
        val query = buildString {
            filter.toQuery().forEach { (k, v) -> appendParam(k, v) }
            appendParam("page", page.toString())
            appendParam("per_page", perPage.toString())
        }
        return api.get("api/anime?$query")
    }

    suspend fun detail(uid: String): AnimeDetail = api.get("api/anime/${uid.urlPath()}")

    suspend fun filters(): Filters = api.get("api/filters")

    suspend fun genres(): List<Genre> = api.get<GenresResponse>("api/genres?category=genre&min_count=3").genres

    suspend fun suggest(term: String, limit: Int = 8): List<Suggestion> =
        api.get("api/search/suggest?q=${term.urlParam()}&limit=$limit")

    // ------------------------------------------------------------------ auth

    suspend fun register(username: String, email: String?, password: String): PublicUser {
        val payload = RegisterPayload(username, email?.takeIf { it.isNotBlank() }, password)
        val response: AuthResponse = api.post("api/auth/register", api.encode(payload))
        session.setToken(response.token)
        return response.user
    }

    suspend fun login(login: String, password: String): PublicUser {
        val response: AuthResponse = api.post("api/auth/login", api.encode(LoginPayload(login, password)))
        session.setToken(response.token)
        return response.user
    }

    suspend fun me(): PublicUser = api.get("api/auth/me")

    suspend fun logout() {
        // Clear locally first: whether the network call succeeds must not
        // decide whether the user stays signed in on this device.
        session.setToken(null)
        runCatching { api.post<Unit>("api/auth/logout") }
    }

    /** Confirms a stored token is still good; clears it if not. */
    suspend fun refreshSession(): PublicUser? = try {
        me()
    } catch (e: ApiException.Unauthorized) {
        null
    } catch (e: Exception) {
        null
    }

    // -------------------------------------------------------------- watchlist

    /**
     * Toggles the star, touching nothing else.
     *
     * This sends [FavoriteToggle] rather than [UpsertPayload] on purpose.
     * `POST /api/favorites` has PATCH semantics: a field that is *absent* is
     * left as it is, and a field that is an explicit `null` is erased — the
     * server reads those three fields as `Option<Option<T>>` precisely to tell
     * the two apart. The request encoder writes every property including nulls
     * (`explicitNulls = true`), so a toggle built from [UpsertPayload] sends
     * `"score": null, "progress": null, "notes": null` and silently deletes
     * whatever the user had entered on the detail page.
     *
     * [FavoriteToggle] has no nullable property, so it cannot express "clear"
     * even by accident. Only the detail page's full form may clear a field, and
     * that is what [saveEntry] is for.
     */
    suspend fun favorite(uid: String, favorite: Boolean) {
        val payload = FavoriteToggle(uid = uid, isFavorite = favorite)
        api.post<LibraryEntry>("api/favorites", api.encode(payload))
    }

    suspend fun saveEntry(payload: UpsertPayload): LibraryEntry =
        api.post("api/favorites", api.encode(payload))

    suspend fun removeFromList(uid: String) {
        api.delete("api/favorites/${uid.urlPath()}")
    }

    /**
     * The watchlist rows, in the same envelope the catalogue uses.
     *
     * It is a `Paged`, not a bare array: `GET /api/favorites` answers with
     * `items`/`page`/`per_page`/`total`/`total_pages`/`has_more`, because the
     * web frontend draws the watchlist and the catalogue through one code path
     * that reads `items` and `total`. Asking for a `List<ListEntry>` here threw
     * a `SerializationException` on the first `{` — inside a `runCatching`, so
     * the catalogue's stars silently never lit up, and inside a `catch (e:
     * ApiException)`, which a serialization error is not, so the watchlist
     * screen hung on its spinner forever. The names all matched; only the shape
     * was wrong, and only a real request could have said so.
     *
     * `offset` is sent so the envelope's `total` and `has_more` mean something
     * a caller can act on: the rows past the first `limit` are otherwise
     * unreachable from here.
     */
    suspend fun watchlist(
        status: WatchStatus? = null,
        favoritesOnly: Boolean = false,
        limit: Int = 200,
        offset: Int = 0,
    ): Paged<ListEntry> {
        val query = buildString {
            status?.let { appendParam("status", it.api) }
            if (favoritesOnly) appendParam("favorites", "1")
            appendParam("limit", limit.toString())
            appendParam("offset", offset.toString())
        }
        return api.get("api/favorites?$query")
    }

    suspend fun counts(): FavoritesCounts = api.get("api/favorites/counts")

    // ------------------------------------------------------------------ misc

    fun coverUrl(raw: String?): String? = api.proxied(raw)

    private fun StringBuilder.appendParam(name: String, value: String) {
        if (isNotEmpty()) append('&')
        append(name).append('=').append(URLEncoder.encode(value, "UTF-8"))
    }
}

/** uid looks like `al:16498`; a colon is legal in a path segment but encoding
 *  it keeps the URL unambiguous for proxies in the middle. */
private fun String.urlPath(): String = URLEncoder.encode(this, "UTF-8").replace("+", "%20")

private fun String.urlParam(): String = URLEncoder.encode(this, "UTF-8")

@Serializable
data class RegisterPayload(
    val username: String,
    val email: String? = null,
    val password: String,
)

@Serializable
data class LoginPayload(
    val login: String,
    val password: String,
)

@Serializable
data class UpsertPayload(
    val uid: String,
    val status: String? = null,
    // The name strategy in `ApiClient` already produces `is_favorite`; the
    // explicit name is kept because a request body is the one place where a
    // silent mismatch is a 400 rather than a default value.
    @kotlinx.serialization.SerialName("is_favorite") val isFavorite: Boolean? = null,
    val score: Int? = null,
    val progress: Int? = null,
    val notes: String? = null,
)

/**
 * Body of the star toggle — see [AnimeRepository.favorite].
 *
 * Every property is non-null and none has a default, so the request encoder
 * cannot add a key the server would read as "clear this field". Reusing
 * [UpsertPayload] here is what made tapping the star erase the score, the
 * progress and the notes.
 */
@Serializable
data class FavoriteToggle(
    val uid: String,
    val isFavorite: Boolean,
    )
