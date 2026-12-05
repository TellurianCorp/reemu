//! Cliente WHIP do app: abre a sessão com o servidor de mídia (POST da oferta SDP,
//! resposta SDP e URL do recurso) e a encerra (DELETE do recurso).
//! A URL do WHIP carrega a credencial de publicação, então nenhum erro, log, `Display`
//! ou `Debug` deste módulo pode conter a URL, o bearer ou o SDP: os erros são só códigos
//! e nunca repassam o texto do `reqwest`, cuja mensagem inclui a URL.

use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION};
use reqwest::StatusCode;

/// Tamanho máximo aceito para o SDP de resposta (o real tem poucos KB).
const MAX_ANSWER_BYTES: usize = 64 * 1024;

/// Resposta do servidor à oferta. Guarda o SDP, por isso não deriva `Debug`.
pub struct WhipAnswer {
    pub sdp: String,
    /// URL do recurso (cabeçalho `Location`), já absoluta. É o alvo do DELETE.
    pub resource: Option<String>,
}

impl std::fmt::Debug for WhipAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WhipAnswer").finish_non_exhaustive()
    }
}

/// Falhas do WHIP. Não carregam texto de fora: só o código HTTP, quando há.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum WhipError {
    #[error("o servidor de mídia recusou a transmissão (HTTP {0})")]
    Status(u16),
    #[error("sem resposta do servidor de mídia")]
    Network,
    #[error("resposta inválida do servidor de mídia")]
    BadAnswer,
}

/// Cliente para o WHIP: prazo de 10 s por pedido, sem seguir redirecionamento
/// (um redirecionamento levaria a credencial a outro endereço). Não há cliente reserva
/// se a construção falhar: um cliente padrão seguiria redirecionamentos.
pub fn http_client() -> Result<reqwest::Client, WhipError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| WhipError::Network)
}

/// Envia a oferta e devolve a resposta SDP. Só o 201 é sucesso. Um `Location` de outra
/// origem é descartado (`resource` fica `None`): a credencial não sai da origem da oferta.
pub async fn post_offer(
    http: &reqwest::Client,
    url: &str,
    bearer: Option<&str>,
    offer: &str,
) -> Result<WhipAnswer, WhipError> {
    let base = url::Url::parse(url).map_err(|_| WhipError::BadAnswer)?;
    let mut req = http
        .post(base.clone())
        .header(CONTENT_TYPE, "application/sdp")
        .body(offer.to_owned());
    if let Some(token) = bearer {
        req = req.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let resp = req.send().await.map_err(|_| WhipError::Network)?;
    let status = resp.status();
    if !status.is_success() {
        return Err(WhipError::Status(status.as_u16()));
    }
    if status != StatusCode::CREATED {
        return Err(WhipError::BadAnswer);
    }
    let resource = resp
        .headers()
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|loc| !loc.is_empty())
        .and_then(|loc| base.join(loc).ok())
        .filter(|target| target.origin() == base.origin())
        .map(String::from);
    let sdp = read_answer(resp).await?;
    Ok(WhipAnswer { sdp, resource })
}

/// Lê o corpo da resposta até `MAX_ANSWER_BYTES`, parando ao passar do limite, e só
/// aceita um SDP (começa com `v=0`, ignorando espaço no início).
async fn read_answer(mut resp: reqwest::Response) -> Result<String, WhipError> {
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_ANSWER_BYTES as u64)
    {
        return Err(WhipError::BadAnswer);
    }
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| WhipError::Network)? {
        if body.len() + chunk.len() > MAX_ANSWER_BYTES {
            return Err(WhipError::BadAnswer);
        }
        body.extend_from_slice(&chunk);
    }
    let sdp = String::from_utf8(body).map_err(|_| WhipError::BadAnswer)?;
    if !sdp.trim_start().starts_with("v=0") {
        return Err(WhipError::BadAnswer);
    }
    Ok(sdp)
}

/// Encerra a sessão. Aceita 200, 204 e 404: depois de parar o publicador o servidor
/// já pode ter soltado a sessão.
pub async fn delete(
    http: &reqwest::Client,
    resource: &str,
    bearer: Option<&str>,
) -> Result<(), WhipError> {
    let target = url::Url::parse(resource).map_err(|_| WhipError::BadAnswer)?;
    let mut req = http.delete(target);
    if let Some(token) = bearer {
        req = req.header(AUTHORIZATION, format!("Bearer {token}"));
    }
    let resp = req.send().await.map_err(|_| WhipError::Network)?;
    match resp.status().as_u16() {
        200 | 204 | 404 => Ok(()),
        code => Err(WhipError::Status(code)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, header_exists, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const SDP: &str = "v=0\r\ns=answer\r\n";
    const OFFER: &str = "v=0\r\ns=offer\r\n";

    fn whip_url(server: &MockServer) -> String {
        format!("{}/live/x/whip", server.uri())
    }

    fn created(location: Option<&str>) -> ResponseTemplate {
        let mut r = ResponseTemplate::new(201).set_body_string(SDP);
        if let Some(l) = location {
            r = r.insert_header("Location", l);
        }
        r
    }

    #[tokio::test]
    async fn post_sends_the_offer_as_sdp() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/live/x/whip"))
            .and(header("content-type", "application/sdp"))
            .and(wiremock::matchers::body_string(OFFER))
            .respond_with(created(None))
            .expect(1)
            .mount(&server)
            .await;
        let answer = post_offer(&http_client().unwrap(), &whip_url(&server), None, OFFER)
            .await
            .unwrap();
        assert_eq!(answer.sdp, SDP);
    }

    #[tokio::test]
    async fn bearer_goes_only_in_the_header() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(created(None))
            .mount(&server)
            .await;
        let http = http_client().unwrap();
        post_offer(&http, &whip_url(&server), Some("abc"), OFFER)
            .await
            .unwrap();
        post_offer(&http, &whip_url(&server), None, OFFER)
            .await
            .unwrap();
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(
            reqs[0]
                .headers
                .get("authorization")
                .unwrap()
                .to_str()
                .unwrap(),
            "Bearer abc"
        );
        assert!(reqs[0].url.query().is_none());
        assert!(!reqs[0].url.as_str().contains("abc"));
        assert!(reqs[1].headers.get("authorization").is_none());
    }

    #[tokio::test]
    async fn relative_location_becomes_absolute() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/live/x/whip"))
            .respond_with(created(Some("/live/x/whip/123")))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/abs"))
            .respond_with(created(Some(&format!("{}/res/9", server.uri()))))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/none"))
            .respond_with(created(None))
            .mount(&server)
            .await;
        let http = http_client().unwrap();
        let rel = post_offer(&http, &whip_url(&server), None, OFFER)
            .await
            .unwrap();
        assert_eq!(
            rel.resource,
            Some(format!("{}/live/x/whip/123", server.uri()))
        );
        let abs = post_offer(&http, &format!("{}/abs", server.uri()), None, OFFER)
            .await
            .unwrap();
        assert_eq!(
            abs.resource.as_deref(),
            Some(format!("{}/res/9", server.uri()).as_str())
        );
        let none = post_offer(&http, &format!("{}/none", server.uri()), None, OFFER)
            .await
            .unwrap();
        assert_eq!(none.resource, None);
    }

    #[tokio::test]
    async fn a_location_on_another_host_is_dropped() {
        let server = MockServer::start().await;
        let other_port = server.address().port().wrapping_add(1);
        let own_other_port = format!("http://127.0.0.1:{other_port}/live/x/whip/123");
        let http = http_client().unwrap();
        for loc in [
            "http://203.0.113.9/live/x/whip/123".to_string(),
            own_other_port,
        ] {
            server.reset().await;
            Mock::given(method("POST"))
                .respond_with(created(Some(&loc)))
                .mount(&server)
                .await;
            let answer = post_offer(&http, &whip_url(&server), Some("abc"), OFFER)
                .await
                .unwrap();
            assert_eq!(answer.resource, None, "{loc}");
        }
    }

    #[tokio::test]
    async fn an_oversized_answer_is_refused() {
        let server = MockServer::start().await;
        let body = format!("v=0\r\n{}", "a".repeat(MAX_ANSWER_BYTES + 1));
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_string(body))
            .mount(&server)
            .await;
        let err = post_offer(&http_client().unwrap(), &whip_url(&server), None, OFFER)
            .await
            .unwrap_err();
        assert_eq!(err, WhipError::BadAnswer);
    }

    #[tokio::test]
    async fn a_non_sdp_answer_is_refused() {
        let http = http_client().unwrap();
        for body in ["<html>erro</html>", "{\"error\":\"x\"}"] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(201).set_body_string(body))
                .mount(&server)
                .await;
            let err = post_offer(&http, &whip_url(&server), None, OFFER)
                .await
                .unwrap_err();
            assert_eq!(err, WhipError::BadAnswer, "{body}");
        }
    }

    #[tokio::test]
    async fn a_blank_location_is_absent() {
        let http = http_client().unwrap();
        for loc in ["", "   "] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(created(Some(loc)))
                .mount(&server)
                .await;
            let answer = post_offer(&http, &whip_url(&server), None, OFFER)
                .await
                .unwrap();
            assert_eq!(answer.resource, None, "{loc:?}");
        }
    }

    #[tokio::test]
    async fn refusals_keep_the_code() {
        let http = http_client().unwrap();
        for code in [401u16, 403, 404, 503] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(code))
                .mount(&server)
                .await;
            let err = post_offer(&http, &whip_url(&server), None, OFFER)
                .await
                .unwrap_err();
            assert_eq!(err, WhipError::Status(code));
        }
    }

    #[tokio::test]
    async fn other_success_codes_are_not_accepted() {
        let http = http_client().unwrap();
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/ok200"))
            .respond_with(ResponseTemplate::new(200).set_body_string(SDP))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/empty"))
            .respond_with(ResponseTemplate::new(201))
            .mount(&server)
            .await;
        let a = post_offer(&http, &format!("{}/ok200", server.uri()), None, OFFER).await;
        assert_eq!(a.unwrap_err(), WhipError::BadAnswer);
        let b = post_offer(&http, &format!("{}/empty", server.uri()), None, OFFER).await;
        assert_eq!(b.unwrap_err(), WhipError::BadAnswer);
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/live/x/whip"))
            .respond_with(ResponseTemplate::new(307).insert_header("Location", "/elsewhere"))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/elsewhere"))
            .respond_with(created(None))
            .expect(0)
            .mount(&server)
            .await;
        let err = post_offer(
            &http_client().unwrap(),
            &whip_url(&server),
            Some("abc"),
            OFFER,
        )
        .await
        .unwrap_err();
        assert_eq!(err, WhipError::Status(307));
        let reqs = server.received_requests().await.unwrap();
        assert!(reqs.iter().all(|r| r.url.path() != "/elsewhere"));
    }

    #[tokio::test]
    async fn dead_server_is_network() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let err = post_offer(
            &http_client().unwrap(),
            &format!("http://127.0.0.1:{port}/whip"),
            None,
            OFFER,
        )
        .await
        .unwrap_err();
        assert_eq!(err, WhipError::Network);
    }

    #[tokio::test]
    async fn delete_accepts_gone_sessions() {
        let http = http_client().unwrap();
        for code in [200u16, 204, 404] {
            let server = MockServer::start().await;
            Mock::given(method("DELETE"))
                .and(header_exists("authorization"))
                .respond_with(ResponseTemplate::new(code))
                .expect(1)
                .mount(&server)
                .await;
            let target = format!("{}/res/1", server.uri());
            assert_eq!(delete(&http, &target, Some("abc")).await, Ok(()));
            let reqs = server.received_requests().await.unwrap();
            assert_eq!(
                reqs[0]
                    .headers
                    .get("authorization")
                    .unwrap()
                    .to_str()
                    .unwrap(),
                "Bearer abc"
            );
        }
        let server = MockServer::start().await;
        Mock::given(method("DELETE"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        let target = format!("{}/res/1", server.uri());
        assert_eq!(
            delete(&http, &target, None).await,
            Err(WhipError::Status(500))
        );
    }

    #[tokio::test]
    async fn errors_carry_no_secret() {
        let http = http_client().unwrap();
        let server = MockServer::start().await;
        let addr = server.address().to_string();
        let mut errors = Vec::new();
        for code in [401u16, 403, 404, 503, 307, 200] {
            let s = MockServer::start().await;
            Mock::given(method("POST"))
                .respond_with(ResponseTemplate::new(code).set_body_string(SDP))
                .mount(&s)
                .await;
            let url = format!("{}/live/abc/whip", s.uri());
            let e = post_offer(&http, &url, Some("abc"), OFFER)
                .await
                .unwrap_err();
            errors.push((e, s.address().to_string()));
        }
        let dead = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = dead.local_addr().unwrap().port();
        drop(dead);
        let e = post_offer(
            &http,
            &format!("http://127.0.0.1:{port}/live/abc/whip"),
            Some("abc"),
            OFFER,
        )
        .await
        .unwrap_err();
        errors.push((e, format!("127.0.0.1:{port}")));
        let e = delete(&http, &format!("http://127.0.0.1:{port}/r"), Some("abc"))
            .await
            .unwrap_err();
        errors.push((e, format!("127.0.0.1:{port}")));
        for (e, host) in errors {
            for text in [format!("{e}"), format!("{e:?}")] {
                assert!(!text.contains("abc"), "{text}");
                assert!(!text.contains(&host), "{text}");
                assert!(!text.contains(&addr), "{text}");
                assert!(!text.contains("v=0"), "{text}");
            }
        }
        let answer = WhipAnswer {
            sdp: SDP.into(),
            resource: Some("http://h/secret".into()),
        };
        let dbg = format!("{answer:?}");
        assert!(!dbg.contains("v=0") && !dbg.contains("secret"));
    }
}
