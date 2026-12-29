//! Xmip's side: the four calls a Location makes, each one request with a
//! bearer token over one connection.
//!
//! The REST API, because it is one HTTP call per operation and answers in
//! a shape serde reads: `POST /v1/projects/<p>/topics/<t>:publish`,
//! `POST /v1/projects/<p>/subscriptions/<s>:pull`, `POST …:acknowledge`,
//! `POST …:modifyAckDeadline`.
//! The token is what its identity's presenter says, `Authorization: Bearer`
//! (`authenticate/bearer`), as it is, or one had for a service account's key
//! and renewed as a call finds it near its end (`http::grant`).

use std::fmt;
use std::time::Duration;

use codec::base64;
use serde_json::{Value, json};
use transport::error::{Result, protocol_error};

use http::endpoint::{Connections, Offer};
use http::grant::Authorization;
use http::status;
use net::Endpoint;
use net::http::{Request, Response};

/// The most one pull hands back.
pub const MAX_MESSAGES: u8 = 10;

/// One message as it came off the subscription.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Received {
    pub ack_id: String,
    pub id: String,
    pub data: Vec<u8>,
    /// The message's attributes, as the publisher set them: what it says
    /// of itself beside the data.
    pub attributes: Vec<(String, String)>,
}

/// One Pub/Sub endpoint as a Location speaks to it, each request bearing
/// the token its identity's presenter says, or one had for its service
/// account's key.
pub struct Client {
    endpoint: Endpoint,
    authorization: Authorization,
    timeout: Option<Duration>,
    /// The connections kept to the service, shared with the transport
    /// that made this client.
    connections: Connections,
}

/// Its `Authorization` carries a secret, so is never shown.
impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Client")
            .field("endpoint", &self.endpoint)
            .field("timeout", &self.timeout)
            .finish_non_exhaustive()
    }
}

impl Client {
    /// Speak to the Pub/Sub endpoint at `endpoint` — `http://host:port` or
    /// `https://host:port`, `https://pubsub.googleapis.com` at Google —
    /// presenting `authorization`, the `Authorization` value its identity's
    /// presenter said, `Bearer <token>`, or one renewed for a service
    /// account's key (`http::grant`).
    ///
    /// # Errors
    /// Where `endpoint` is not an HTTP URL, or a token would go to it in
    /// the clear ([`Authorization::to`]).
    pub fn new(endpoint: &str, authorization: impl Into<Authorization>) -> Result<Self> {
        let endpoint = Endpoint::parse(endpoint)?;
        Ok(Self {
            authorization: authorization.into().to(&endpoint)?,
            endpoint,
            timeout: None,
            connections: Connections::new(),
        })
    }

    /// Give up on an endpoint that stops answering after `timeout`; wait
    /// as long as the connection does where it is `None`.
    #[must_use]
    pub const fn timing_out_after(mut self, timeout: Option<Duration>) -> Self {
        self.timeout = timeout;
        self
    }

    /// Keep connections among `connections`, which the transport holds
    /// across every client it makes.
    #[must_use]
    pub fn sharing(mut self, connections: Connections) -> Self {
        self.connections = connections;
        self
    }

    /// Publish `bytes` as one message to `topic` — `projects/<p>/topics/<t>`
    /// — and learn its id.
    ///
    /// # Errors
    /// Where the endpoint refused or could not be reached, or answered
    /// with no id.
    pub fn publish(&self, topic: &str, bytes: &[u8]) -> Result<String> {
        // Written around the encoded text rather than through a JSON value:
        // base 64 needs no escaping, and escaping a payload at the ceiling
        // took long enough in a debug build that the far end stopped waiting
        // for the connection (2026-09-24).
        let body = format!(r#"{{"messages":[{{"data":"{}"}}]}}"#, base64::encode(bytes));
        let answer = self.call(topic, "publish", body.into_bytes())?;
        answer
            .pointer("/messageIds/0")
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| protocol_error("a publish answered with no messageIds"))
    }

    /// Up to `most` messages, and [`MAX_MESSAGES`] at most, from `subscription` —
    /// `projects/<p>/subscriptions/<s>` — each held until it is
    /// acknowledged.
    ///
    /// # Errors
    /// Where the endpoint refused, could not be reached, or answered with
    /// messages that are not base64.
    pub fn pull(&self, subscription: &str, most: usize) -> Result<Vec<Received>> {
        let most = u8::try_from(most).map_or(MAX_MESSAGES, |most| most.clamp(1, MAX_MESSAGES));
        let document = json!({ "maxMessages": most });
        let mut answer = self.call(subscription, "pull", document.to_string().into_bytes())?;
        // Each message's texts are taken out of the answer, not copied.
        match answer.get_mut("receivedMessages").map(Value::take) {
            Some(Value::Array(each)) => each.into_iter().map(received).collect(),
            _ => Ok(Vec::new()),
        }
    }

    /// Acknowledge the messages `ack_ids` were received with: they are
    /// Streams now, and leave the subscription.
    ///
    /// # Errors
    /// Where the endpoint refused or could not be reached.
    pub fn acknowledge(&self, subscription: &str, ack_ids: &[String]) -> Result<()> {
        let document = json!({ "ackIds": ack_ids });
        self.call(
            subscription,
            "acknowledge",
            document.to_string().into_bytes(),
        )
        .map(|_| ())
    }

    /// Nack the messages `ack_ids` were received with — their deadline set
    /// to zero seconds — so the subscription offers them to the next pull
    /// at once, rather than after the deadline lapses.
    ///
    /// # Errors
    /// Where the endpoint refused or could not be reached.
    pub fn nack(&self, subscription: &str, ack_ids: &[String]) -> Result<()> {
        let document = json!({ "ackIds": ack_ids, "ackDeadlineSeconds": 0 });
        self.call(
            subscription,
            "modifyAckDeadline",
            document.to_string().into_bytes(),
        )
        .map(|_| ())
    }

    /// One `POST` of `body` to `resource`'s `verb`: the body moves into the
    /// request, never copied.
    fn call(&self, resource: &str, verb: &str, body: Vec<u8>) -> Result<Value> {
        let request = Request {
            body,
            ..Request::new("POST", format!("/v1/{resource}:{verb}"))
                .header(codec::header::HOST, &self.endpoint.authority())
                .header(codec::header::CONTENT_TYPE, codec::mime::JSON)
        };
        let answer = self.authorization.exchange(request, |request| {
            self.connections
                .exchange(&self.endpoint, self.timeout, Offer::Http11, request)
        })?;
        let answer = judge(answer)?;
        serde_json::from_slice(&answer.body)
            .map_err(|e| protocol_error(format!("an answer that is not JSON: {e}")))
    }
}

/// One received message as the API writes it, read back: its texts taken
/// out of `value`.
fn received(mut value: Value) -> Result<Received> {
    let data = base64::decode(text(&value, "/message/data"))
        .map_err(|e| protocol_error(format!("a message whose data is not base64: {e}")))?;
    let attributes = match value.pointer_mut("/message/attributes").map(Value::take) {
        Some(Value::Object(attributes)) => attributes
            .into_iter()
            .filter_map(|(name, value)| match value {
                Value::String(value) => Some((name, value)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    Ok(Received {
        ack_id: taken(&mut value, "/ackId"),
        id: taken(&mut value, "/message/messageId"),
        data,
        attributes,
    })
}

/// The text a document holds at `pointer`, taken out of it: empty where it
/// holds none or holds no text there.
fn taken(document: &mut Value, pointer: &str) -> String {
    match document.pointer_mut(pointer).map(Value::take) {
        Some(Value::String(text)) => text,
        _ => String::new(),
    }
}

/// The text a document holds at `pointer`, on either side: empty where it
/// holds none or holds no text there.
pub(crate) fn text<'a>(document: &'a Value, pointer: &str) -> &'a str {
    document
        .pointer(pointer)
        .and_then(Value::as_str)
        .unwrap_or_default()
}

/// A 2xx answer as it is; anything else as a failure naming the status and
/// the message the service put in the body, retryable where HTTP says come
/// back.
///
/// # Errors
/// Where the status is not 2xx.
pub fn judge(response: Response) -> Result<Response> {
    status::judge("Pub/Sub", response, reason, |_| false)
}

/// The message an error answer carries, or nothing.
fn reason(response: &Response) -> String {
    serde_json::from_slice::<Value>(&response.body)
        .ok()
        .and_then(|error| {
            error
                .pointer("/error/message")?
                .as_str()
                .map(str::to_string)
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Event, Session};
    use http::{bearer, fixture};
    use std::assert_matches;
    use transport::socket;

    const TOPIC: &str = "projects/party-x/topics/orders";
    const SUBSCRIPTION: &str = "projects/party-x/subscriptions/orders-xmip";

    #[test]
    fn the_three_calls_reach_a_session_and_come_back_shaped_as_the_api_shapes_them() {
        let (listener, address) = socket::bind_tcp("127.0.0.1:0").expect("bind");
        let session = Session::new("ya29.token")
            .subscribing(SUBSCRIPTION, TOPIC)
            .timing_out_after(Some(Duration::from_secs(2)));
        let far_end = fixture::serving(session, listener, 6, Session::serve_one);
        let authorization = bearer::authorization("ya29.token");
        let client = Client::new(&format!("http://{address}"), &authorization)
            .expect("endpoint")
            .timing_out_after(Some(Duration::from_secs(2)));
        let id = client.publish(TOPIC, b"UNA:+.? '").expect("published");
        assert!(!id.is_empty(), "an id came back");
        client.publish(TOPIC, &[0, 0xff, b'\n']).expect("published");
        let pulled = client.pull(SUBSCRIPTION, usize::MAX).expect("pulled");
        assert_eq!(pulled.len(), 2);
        assert_eq!(pulled[0].id, id);
        assert_eq!(pulled[0].data, b"UNA:+.? '");
        assert_eq!(pulled[1].data, [0, 0xff, b'\n']);
        assert_eq!(
            client.pull(SUBSCRIPTION, usize::MAX).expect("pulled"),
            [] as [Received; 0]
        );
        client
            .acknowledge(SUBSCRIPTION, &[pulled[0].ack_id.clone()])
            .expect("acknowledged");
        let missing = client
            .pull("projects/party-x/subscriptions/nobody", usize::MAX)
            .expect_err("no such subscription");
        assert!(missing.message.contains("404"), "{missing}");
        assert!(!missing.retryable);
        let (session, events) = far_end.join().expect("thread");
        assert_eq!(session.messages().len(), 1, "one left in flight");
        assert_matches!(&events[2], Event::Pulled { count: 2, .. });
        assert_eq!(events[4], Event::Acknowledged(vec![id]));
        assert_eq!(events[5], Event::Refused("NOT_FOUND".to_string()));
    }

    #[test]
    fn a_server_failure_is_worth_repeating_and_a_client_one_is_not() {
        assert!(judge(Response::new(503)).expect_err("server").retryable);
        assert!(judge(Response::new(429)).expect_err("throttled").retryable);
        let body = br#"{"error":{"code":403,"message":"no","status":"PERMISSION_DENIED"}}"#;
        let failure = judge(Response::new(403).body(body)).expect_err("forbidden");
        assert!(!failure.retryable);
        assert_eq!(failure.message, "Pub/Sub answered 403 no");
        assert_matches!(Client::new("pubsub.local", "t"), Err(_));
        let nobody = Client::new("http://127.0.0.1:1", "t").expect("ok");
        assert!(
            nobody
                .pull(SUBSCRIPTION, usize::MAX)
                .expect_err("nobody")
                .retryable
        );
        assert_matches!(
            received(json!({ "message": { "data": "not base64!" } })),
            Err(_)
        );
    }

    #[test]
    fn a_pulled_message_keeps_the_attributes_its_publisher_set() {
        let pulled = received(json!({
            "ackId": "a1",
            "message": { "messageId": "m1", "data": "", "attributes": { "sender": "c1" } }
        }))
        .expect("received");
        assert_eq!(
            pulled.attributes,
            [("sender".to_string(), "c1".to_string())]
        );
        assert_eq!((pulled.ack_id.as_str(), pulled.id.as_str()), ("a1", "m1"));
    }
}
