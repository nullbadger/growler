# Security

Growler is an alpha. The package is not published yet. There is no public security-reporting program yet. If you are embedding this tree, treat loopback refusal as a deployment precaution, not a security boundary: a reverse proxy can still publish the port.

## What the library does

- Authentication fails closed. No caller means `unauthorized` and no resolver runs, unless the server explicitly allows anonymous.
- Authentication runs before the body is read or inflated.
- Credentials in the body are ignored.
- Request size, CBOR depth, selection depth, selection node count, slice length, and static cost are enforced.
- An internal resolver message is replaced with `"internal"` on the wire. `details`, if the resolver set them, are still sent.
- Cookie authentication requires an allowlisted `Origin` and rejects `Sec-Fetch-Site: cross-site`.
- Token compares in the sample authenticators are constant-time.

## What the embedder still owns

- No authorizer means every field is allowed. A field-name denylist is not tenant isolation. Row and tenant checks belong in the resolver, before list indexes are applied.
- Denying a by-id method in the authorizer leaks existence, because the method never runs. Return `not_found` for both a miss and a hidden row.
- Miss and deny are not required to take the same time.
- Idempotency is in-memory. A crash between a committed side effect and the return record can double-apply. In-flight is `conflict`, not a wait.
- Stderr is not a redaction boundary. An internal slot logs the path and the code, not the resolver message. Do not put secrets in resolver messages or `details`.
- Live does not reauthenticate a long-lived POST. Credential expiry is an application policy.
