use enclave::{AttestationDocument, MatchToken, PartyToken, verify_attestation};
use engine::{MatchReport, VerificationLevel};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::{Method, Request};
use hyper_util::client::legacy::Client;
use hyper_util::rt::TokioExecutor;
use serde::{Deserialize, Serialize};

#[derive(Clone)]
pub struct EnclaveClient {
    base_url: String,
    allow_local_attestation: bool,
}

#[derive(Serialize)]
struct AttestReq<'a> {
    nonce: &'a str,
}

#[derive(Serialize)]
struct CombineReq<'a> {
    room_id: &'a str,
    seeker_token: &'a PartyToken,
    tutor_token: &'a PartyToken,
    report: &'a MatchReport,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CombineResponse {
    pub outcome: String,
    pub match_token: Option<MatchToken>,
    pub flagged_sides: Vec<String>,
}

#[derive(Serialize)]
struct MintPartyReq<'a> {
    room_id: &'a str,
    side: &'a str,
    level: &'a VerificationLevel,
    persona: &'a str,
    method: enclave::AuthMethod,
}

impl EnclaveClient {
    pub fn new(base_url: String, allow_local_attestation: bool) -> Self {
        Self {
            base_url: base_url.trim_end_matches('/').to_string(),
            allow_local_attestation,
        }
    }

    async fn post_json(&self, path: &str, body: Vec<u8>) -> Result<(u16, Vec<u8>), String> {
        let uri = format!("{}{path}", self.base_url);
        let req = Request::builder()
            .method(Method::POST)
            .uri(&uri)
            .header("content-type", "application/json")
            .body(Full::new(Bytes::from(body)))
            .map_err(|e| e.to_string())?;
        let client = Client::builder(TokioExecutor::new()).build_http();
        let resp = client.request(req).await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        let bytes = resp
            .into_body()
            .collect()
            .await
            .map_err(|e| e.to_string())?
            .to_bytes()
            .to_vec();
        Ok((status, bytes))
    }

    pub async fn health(&self) -> Result<bool, String> {
        let uri = format!("{}/v1/health", self.base_url);
        let client = Client::builder(TokioExecutor::new()).build_http::<Full<Bytes>>();
        let resp = client
            .get(
                uri.parse()
                    .map_err(|e: hyper::http::uri::InvalidUri| e.to_string())?,
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(resp.status().is_success())
    }

    pub async fn attest(&self, nonce: &str) -> Result<AttestationDocument, String> {
        let body = serde_json::to_vec(&AttestReq { nonce }).map_err(|e| e.to_string())?;
        let (status, bytes) = self.post_json("/v1/attestation", body).await?;
        if status != 200 {
            return Err(format!("attestation failed with status {status}"));
        }
        let doc: AttestationDocument = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        verify_attestation(&doc, self.allow_local_attestation, nonce).map_err(|e| e.to_string())?;
        Ok(doc)
    }

    pub async fn mint_fake_party_token(
        &self,
        room_id: &str,
        side: &str,
        level: &VerificationLevel,
        persona: &str,
        method: enclave::AuthMethod,
    ) -> Result<PartyToken, String> {
        let body = serde_json::to_vec(&MintPartyReq {
            room_id,
            side,
            level,
            persona,
            method,
        })
        .map_err(|e| e.to_string())?;
        let (status, bytes) = self.post_json("/v1/party-token", body).await?;
        if status != 200 {
            return Err(format!("party-token failed with status {status}"));
        }
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }

    pub async fn combine(
        &self,
        room_id: &str,
        seeker_token: &PartyToken,
        tutor_token: &PartyToken,
        report: &MatchReport,
    ) -> Result<CombineResponse, String> {
        let body = serde_json::to_vec(&CombineReq {
            room_id,
            seeker_token,
            tutor_token,
            report,
        })
        .map_err(|e| e.to_string())?;
        let (status, bytes) = self.post_json("/v1/combine", body).await?;
        if status != 200 {
            return Err(format!("combine failed with status {status}"));
        }
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    }
}
