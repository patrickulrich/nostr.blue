<!-- Community Spec: Encrypted Push Notifications (kinds 3079, 3080, 3083) & HTTP Push Relay Wake; local archive for nostr.blue (2026-12-31). -->
# Encrypted Push Notifications & HTTP Push Relay Wake

`draft` `community` `optional`

This community specification defines privacy-preserving push notification registration and wake delivery for mobile Nostr clients across both open **UnifiedPush** distributors and silent-wake **FCM** transports, without exposing plaintext messages or social metadata to push distributors.

## 1. Encrypted Push Control Events (`kinds 3079`, `3080`, `3083`)

Clients manage subscriptions with a user-configured push notification server via [NIP-44](44.md)-encrypted regular events addressed to the push server's public key (`["p", "<push-server-pubkey>"]`) with a strict [NIP-40](40.md) `expiration` window **strictly less than 7 days**:

| Kind | Operation | Encrypted JSON Payload |
|---|---|---|
| `3079` | **Register** | Device token / UnifiedPush endpoint (`https://` public host), monitored `wss://` relay URLs, subscribed event `kinds`, and validity window |
| `3080` | **Deregister** | Device token / registration identifier to revoke on logout or opt-out |
| `3083` | **Preferences** | Updated subscribed `kinds`, muted pubkeys, and delivery preferences |

All outbound endpoints MUST be validated public `https://` or `wss://` URLs (rejecting plaintext `http://`/`ws://`, embedded credentials, loopback, and private/RFC-1918 ranges).

## 2. HTTP Push Relay Registration & Privacy-Preserving Wakes

For direct HTTP push relays (including UnifiedPush gateways):

1. **Endpoint Normalization**: Strip UnifiedPush `?up=1` / `&up=1` transport flags cleanly while preserving any other query parameters, and enforce public HTTPS host validation.
2. **Signed Registration (`kind 22242`)**: Authenticate push endpoint registration using a signed [NIP-42](42.md)-shaped `kind 22242` event bound to the push relay endpoint.
3. **Stripped Gift-Wrap Delivery (`kind 1059`)**: The push relay delivers a `p`-tag-stripped [NIP-59](59.md) `kind 1059` gift wrap inside the push wake payload (or triggers a silent wake on FCM builds). The client verifies the outer Schnorr signature and unwraps locally so push distributors never learn recipient pubkeys, sender identities, or message plaintext.

## 3. Privacy & Platform Isolation

- On FOSS Android builds (`mobile`), push uses **UnifiedPush** with zero Google Play Services; on Google Play builds (`playstore`), push uses silent-wake **FCM** isolated behind `play_services`.
- Whenever a local **Privacy Lock** is active, lock-screen notifications redact DM sender/preview content and disable shade `RemoteInput` inline quick-reply.
