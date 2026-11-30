//! HTTP access to the HTML page collector.
//!
//! Reading is public, like the catalogue: a collected page is just another
//! document. Changing the queue is gated by the same admin token as the
//! catalogue sync, so a visitor cannot turn the server into an open proxy.

use crate::db::Handle;
use crate::error::ApiError;
use crate::pages::{store, Collector};
use actix_web::{web, HttpRequest, HttpResponse, ResponseError};
use serde::Deserialize;
use std::sync::Arc;

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub query: Option<String>,
    pub host: Option<String>,
    pub sort: Option<String>,
    pub page: Option<i64>,
    pub per_page: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct CollectBody {
    pub url: Option<String>,
    pub urls: Option<Vec<String>>,
}

pub async fn list(db: web::Data<Handle>, q: web::Query<ListQuery>) -> HttpResponse {
    let handle = db.into_inner();
    let query = store::PageQuery {
        query: q.query.clone().unwrap_or_default(),
        host: q.host.clone().unwrap_or_default(),
        sort: store::PageSort::parse(q.sort.as_deref().unwrap_or_default()),
        page: q.page.unwrap_or(1),
        per_page: q.per_page.unwrap_or(24),
    };
    // Read the paging values before the query moves into the blocking task.
    // They are also clamped inside the store, but the envelope has to report
    // the same numbers the SQL actually used, not the raw query string.
    let page = query.page.max(1);
    let per_page = query.per_page.clamp(1, 100);
    let result = web::block(move || {
        let conn = handle.conn().map_err(|e| ApiError::internal(e.to_string()))?;
        store::list(&conn, &query, handle.fts_enabled())
            .map_err(ApiError::internal)
    })
    .await;
    match result {
        Ok(Ok((items, total))) => {
            let total_pages = if total == 0 {
                0
            } else {
                (total + per_page - 1) / per_page
            };
            HttpResponse::Ok().json(serde_json::json!({
                "items": items,
                "page": page,
                "per_page": per_page,
                "total": total,
                "total_pages": total_pages,
                "has_more": page < total_pages,
            }))
        }
        Ok(Err(e)) => e.error_response(),
        Err(_) => ApiError::internal("pages list worker failed").error_response(),
    }
}

pub async fn detail(db: web::Data<Handle>, id: web::Path<i64>) -> HttpResponse {
    let handle = db.into_inner();
    let id = *id;
    let result = web::block(move || {
        let conn = handle.conn().map_err(|e| ApiError::internal(e.to_string()))?;
        store::get(&conn, id).map_err(ApiError::internal)
    })
    .await;
    match result {
        Ok(Ok(Some(page))) => HttpResponse::Ok().json(page),
        Ok(Ok(None)) => ApiError::NotFound("Страница не найдена".into()).error_response(),
        Ok(Err(e)) => e.error_response(),
        Err(_) => ApiError::internal("page worker failed").error_response(),
    }
}

pub async fn status(
    db: web::Data<Handle>,
    collector: Option<web::Data<Arc<Collector>>>,
) -> HttpResponse {
    let handle = db.into_inner();
    let result = web::block(move || {
        let conn = handle.conn().map_err(|e| ApiError::internal(e.to_string()))?;
        let stats = store::stats(&conn).map_err(ApiError::internal)?;
        let queue = store::queue(&conn, 20).map_err(ApiError::internal)?;
        Ok::<_, ApiError>((stats, queue))
    })
    .await;
    match result {
        Ok(Ok((stats, queue))) => {
            let (running, limits) = match collector.as_deref() {
                Some(c) => (
                    c.is_running(),
                    serde_json::json!({
                        "max_pages": c.max_pages(),
                        "max_depth": c.max_depth(),
                        "allowed_hosts": c.allowed_hosts(),
                    }),
                ),
                None => (
                    false,
                    serde_json::json!({ "reason": "коллектор отключён в этой сборке" }),
                ),
            };
            HttpResponse::Ok()
                .insert_header(("cache-control", "no-store"))
                .json(serde_json::json!({
                    "stats": stats,
                    "queue": queue,
                    "running": running,
                    "limits": limits,
                }))
        }
        Ok(Err(e)) => e.error_response(),
        Err(_) => ApiError::internal("pages status worker failed").error_response(),
    }
}

pub async fn collect(
    req: HttpRequest,
    admin_token: web::Data<Option<String>>,
    collector: Option<web::Data<Arc<Collector>>>,
    body: web::Json<CollectBody>,
) -> HttpResponse {
    if !crate::api::sync::authorized(&req, admin_token.as_deref()) {
        return ApiError::Forbidden("Для запуска сбора нужен X-Admin-Token".into()).error_response();
    }
    let Some(collector) = collector else {
        return ApiError::internal("коллектор отключён в этой сборке").error_response();
    };
    let mut urls: Vec<String> = body.urls.clone().unwrap_or_default();
    if let Some(url) = &body.url {
        urls.push(url.clone());
    }
    if urls.is_empty() {
        return ApiError::BadRequest("Нужно указать url или urls".into()).error_response();
    }
    let added = match collector.enqueue(&urls, 0) {
        Ok(n) => n,
        Err(e) => return ApiError::internal(e).error_response(),
    };
    if added > 0 && !collector.is_running() {
        let bg = collector.clone();
        tokio::spawn(async move {
            if let Err(e) = bg.run().await {
                crate::error::log_error(&format!("[pages] {}", e));
            }
        });
    }
    HttpResponse::Ok().json(serde_json::json!({ "queued": added, "started": added > 0 }))
}

pub async fn abort(
    req: HttpRequest,
    admin_token: web::Data<Option<String>>,
    collector: Option<web::Data<Arc<Collector>>>,
) -> HttpResponse {
    if !crate::api::sync::authorized(&req, admin_token.as_deref()) {
        return ApiError::Forbidden("Для остановки сбора нужен X-Admin-Token".into()).error_response();
    }
    let Some(collector) = collector else {
        return ApiError::internal("коллектор отключён в этой сборке").error_response();
    };
    collector.request_abort();
    HttpResponse::Ok().json(serde_json::json!({ "aborting": true }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testing::{test_db, TestDb};
    use crate::error::now_ts;
    use crate::pages::store::{enqueue, PageSave};
    use actix_web::body::to_bytes;
    use actix_web::dev::ServiceResponse;
    use actix_web::http::StatusCode;
    use actix_web::{test, App};
    use serde_json::Value;

    fn collector(db: &TestDb) -> Arc<Collector> {
        let mut cfg = crate::config::Config::from_env();
        cfg.page_allowed_hosts = vec!["a.example".to_string()];
        cfg.page_rpm = 600;
        Arc::new(Collector::new(db.handle.clone(), &cfg).expect("collector"))
    }

    macro_rules! app {
        ($db:expr, $collector:expr) => {
            test::init_service(
                App::new()
                    .app_data(web::Data::new($db.handle.clone()))
                    .app_data(web::Data::new(Some(String::from("admin-token"))))
                    .app_data(web::Data::new($collector))
                    .configure(|cfg| crate::api::configure(cfg, 100, &[], "https://anime.test")),
            )
            .await
        };
    }

    async fn body_json<B>(res: ServiceResponse<B>) -> Value
    where
        B: actix_web::body::MessageBody,
        B::Error: std::fmt::Debug,
    {
        let bytes = to_bytes(res.into_body()).await.expect("body");
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    }

    #[actix_web::test]
    async fn the_list_is_an_envelope_like_the_catalogue() {
        let db = test_db();
        store::save(
            &db.conn(),
            &PageSave {
                url: "https://a.example/1",
                host: "a.example",
                depth: 0,
                title: Some("Заголовок".into()),
                description: None,
                lang: None,
                canonical: None,
                headings: vec![],
                text: "текст".into(),
                links: vec![],
                images: vec![],
                status_code: 200,
                etag: None,
                error: None,
            },
            true,
        )
        .unwrap();
        let app = app!(&db, collector(&db));
        let res = test::call_service(&app, test::TestRequest::get().uri("/api/pages").to_request()).await;
        assert_eq!(res.status(), StatusCode::OK);
        let v = body_json(res).await;
        assert_eq!(v["total"], 1);
        assert_eq!(v["items"][0]["title"], "Заголовок");
        assert_eq!(v["has_more"], false);
    }

    #[actix_web::test]
    async fn the_detail_and_status_endpoints_answer() {
        let db = test_db();
        let id = store::save(
            &db.conn(),
            &PageSave {
                url: "https://a.example/1",
                host: "a.example",
                depth: 0,
                title: Some("Заголовок".into()),
                description: None,
                lang: None,
                canonical: None,
                headings: vec!["Раздел".into()],
                text: "текст".into(),
                links: vec![],
                images: vec![],
                status_code: 200,
                etag: None,
                error: None,
            },
            true,
        )
        .unwrap()
        .0;
        let app = app!(&db, collector(&db));
        let res = test::call_service(
            &app,
            test::TestRequest::get()
                .uri(&format!("/api/pages/{}", id))
                .to_request(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        let v = body_json(res).await;
        assert_eq!(v["headings"][0], "Раздел");

        let res = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/api/pages/status")
                .to_request(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        let v = body_json(res).await;
        assert_eq!(v["stats"]["pages"], 1);
        assert_eq!(v["running"], false);
        assert_eq!(v["limits"]["allowed_hosts"][0], "a.example");
    }

    #[actix_web::test]
    async fn an_unknown_page_is_a_json_404() {
        let db = test_db();
        let app = app!(&db, collector(&db));
        let res = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/api/pages/9999")
                .to_request(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let v = body_json(res).await;
        assert_eq!(v["error"]["code"], "not_found");
    }

    #[actix_web::test]
    async fn collecting_requires_the_admin_token() {
        let db = test_db();
        let app = app!(&db, collector(&db));
        let res = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/pages/collect")
                .set_json(serde_json::json!({ "url": "https://a.example/x" }))
                .to_request(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
    }

    #[actix_web::test]
    async fn an_operator_can_queue_a_url_and_abort_a_pass() {
        let db = test_db();
        let app = app!(&db, collector(&db));
        let res = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/pages/collect")
                .insert_header(("x-admin-token", "admin-token"))
                .set_json(serde_json::json!({ "urls": ["https://a.example/x"] }))
                .to_request(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        let v = body_json(res).await;
        assert_eq!(v["queued"], 1);
        // The spawned pass may already have claimed the URL; either way one
        // queue entry existed and the endpoint has to say so.
        let status = test::call_service(
            &app,
            test::TestRequest::get()
                .uri("/api/pages/status")
                .to_request(),
        )
        .await;
        let v = body_json(status).await;
        assert!(v["stats"]["queued"].as_i64().unwrap_or(0) + v["stats"]["in_flight"].as_i64().unwrap_or(0) >= 1);

        let res = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/pages/abort")
                .insert_header(("x-admin-token", "admin-token"))
                .to_request(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[actix_web::test]
    async fn a_disallowed_url_is_not_queued() {
        let db = test_db();
        let app = app!(&db, collector(&db));
        let res = test::call_service(
            &app,
            test::TestRequest::post()
                .uri("/api/pages/collect")
                .insert_header(("x-admin-token", "admin-token"))
                .set_json(serde_json::json!({ "url": "https://evil.example/x" }))
                .to_request(),
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK);
        let v = body_json(res).await;
        assert_eq!(v["queued"], 0);
    }

    // `actix_web::test` is imported as `test`, so the plain `#[test]` attribute
    // would resolve to the async test macro. Use the explicit path here.
    #[actix_web::test]
    async fn the_fixture_uses_the_real_schema() {
        // A hand-written table in a test would let the page endpoints pass
        // while production has no such table at all.
        let db = test_db();
        enqueue(&db.conn(), "https://a.example/x", 0, now_ts()).unwrap();
        assert!(store::stats(&db.conn()).unwrap().queued > 0);
    }
}
