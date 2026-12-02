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

```ts
import { mockClient, type PonsClient } from "@pons/client";
const client: PonsClient = mockClient;
```
