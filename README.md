# xmip-core-transport-google-pub-sub

Google Pub/Sub through its REST API (representational state transfer application programming interface) with a bearer token: one message is one Stream, its id kept beside it and its attributes as headers in the `google-pub-sub` namespace. A Receive Location pulls from a subscription and acknowledges each message once the runtime has given its verdict; a Send Location publishes a Stream as one message to a topic. A technology of [xmip-core-transport](https://github.com/xmip-io/xmip-core-transport).

A Location's address is the API's endpoint, `google-pub-sub://https://pubsub.googleapis.com`. Requests go on connections kept between them (`http::endpoint::Connections`, HTTP/1.1, the Hypertext Transfer Protocol), which the transport hands to every client it makes. The origin URI (Uniform Resource Identifier) is `google-pub-sub://projects/<project>/subscriptions/<subscription>#<id>` for what was pulled.

A pull takes up to ten messages (`MAX_MESSAGES`), and no more than the runtime has room for. A subscription is not an artifact anyone claims: a pulled message is in flight until it is acknowledged, which is the subscription's own claim, so `Transport::claims` answers none.

A Send Location publishes to the topic its `project` and `topic` settings name: it sends to the empty target (`Configured::own_target`, `transport::destination::OWN`), read through `transport::destination::named`. A target naming another topic still wins, `invoices` or `projects/<project>/topics/invoices` (ADR-0064, amendment 2026-11-10). A message carries at most ten mebibytes (`ceiling`), base64 on the wire, so a send gathers the whole body; an empty Stream is refused before a request is made, since a message has data or an attribute and an empty Stream has neither (`refusal`).

## Acknowledgement

A receive acknowledges nothing: every message a pull hands on is whole and stays in flight until the runtime gives its verdict after the whole receive cycle (runtime-model section 5).

- Accepted acknowledges its ack id (`:acknowledge`).
- Refused acknowledges it too: a subscription's dead-letter policy moves a message only after its maximum delivery attempts, and no call dead-letters one message, so a refused message is acknowledged and not pulled again. The runtime has audited the refusal (ADR-0013).
- Failed nacks it (`:modifyAckDeadline` to zero seconds), so the next pull gets it rather than after the subscription's acknowledgement deadline lapses.

A crash before the verdict leaves the message to that deadline: at least once, never a loss.

## Security

- **The wire.** Xmip's TLS (Transport Layer Security, [xmip-core-library-tls](https://github.com/xmip-io/xmip-core-library-tls)) both ways, through the http technology's `tls` feature, which the service links: an `https://` endpoint is protected, an `http://` one, as the tests' far end, is in the clear.
- **What it presents.** A bearer token in `Authorization: Bearer` (`Configured::FRAMES` is `Authorization`, `Configured::OWN` is `Bearer`), on every publish, pull, acknowledge and nack, read as the request is made, so a token set again reaches the next request without a restart (ADR-0015, amendment 2026-11-25). The token is the Location's own `secret`, a `password` secret kept sealed in the Administration Database and set with `Set-XmipSecret` or `xmip secret <name> --set` (ADR-0019, amendment 2026-10-29), or a Party's `bearer` identity, presented by [xmip-core-authenticate-bearer](https://github.com/xmip-io/xmip-core-authenticate-bearer) (ADR-0019 clause 3). No setting names who presents it: a token names its own subject. A Location naming no secret presents an empty token, which the service refuses.
- **A service account's key.** Where the secret is a service account's key file, the JSON (JavaScript Object Notation) Google hands out, set as it is as the `password` secret, the transport signs a JWT (JSON Web Token) with it and exchanges it for a token at the file's `token_uri` (RFC 7523, `http::grant`). The token is kept for every request of the Location and renewed on use, never by a timer: a minute before its end, or once where the service answers `401`. The node must reach the `token_uri` as well as the endpoint; one that is not `https` is refused, but on loopback. A token set as it is lives an hour at most, and an operator sets it again before then.
- **Not spoken yet.** Open problem 278.

## The declaration

`src/declaration.rs` declares the settings below and the scheme `google-pub-sub`, which `Configured` reads; the crate builds with its `declaration` feature alone, as the capability's guide says: [The declaration](https://github.com/xmip-io/xmip-core-transport/blob/main/doc/adding-a-transport.md#the-declaration). The bearer token is never a setting.

| setting | side | default | what it sets |
| --- | --- | --- | --- |
| `project` | both | required | the Google project holding the topic and subscription |
| `topic` | send | required | where a message is published, unless the target names another |
| `subscription` | receive | required | where messages are pulled and acknowledged |
| `timeout` | both | optional | the wait on an endpoint that stops answering |

## Verification

The included workflow is manual-only and calls the versioned shared workflow at
`xmip-io/.github@v1`.
