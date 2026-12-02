// The one place the app picks its backend. Swap in `remoteClient(url, token)`
// when M5 part 2 (remote transport and auth) lands.
import { mockClient, type PonsClient } from "@pons/client";

export const client: PonsClient = mockClient;
