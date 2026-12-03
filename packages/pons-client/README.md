# @pons/client

Types and calls shared by the Pons apps that talk to a Pons backend through
`pons-api`. No runtime dependencies; consumers (Expo/Metro, Vite) compile the
TypeScript source directly.

- `types.ts`: the API types (copied from `apps/desktop/src/api.ts`; keep them in sync).
- `format.ts`: small display helpers (`actorLabel`, `timeAgo`, `parseDiff`, ...).
- `client.ts`: the `PonsClient` interface.
- `mock.ts`: `createMockClient()` / `mockClient`, an in-memory sample repo with
  simulated agents that finish, so UIs can be built without a backend.
- `remote.ts`: `remoteClient(baseUrl, token)`, a fetch-based client for `ponsd`'s
  HTTP transport (`pons daemon serve-remote`, tokens from `pons remote token
  create`), plus `remoteHealth(baseUrl)`. See "Remote access" in docs/SPEC.md.
- `pairing.ts`: `parsePairingUrl` for the desktop's `pons://pair?url=&token=`
  QR codes (and Expo dev-client forms), `normalizeHostUrl`, `accessHeaders`
  for Cloudflare Access.
- `events.ts`: `connectEvents(baseUrl, token, ...)`, a reconnecting
  `GET /v1/events` reader (XMLHttpRequest by default, since React Native's
  fetch can't stream), with `SseParser` and `reconnectDelay`.
- `push.ts`: `enablePush`, the phone's push setup with every failure as a
  reason, and `pushTarget` for routing a tapped push.

`npm test` compiles `test/*.test.ts` and runs them with Node's test runner;
`npx tsc --noEmit` typechecks.

```ts
import { mockClient, type PonsClient } from "@pons/client";
const client: PonsClient = mockClient;
```
