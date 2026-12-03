# Pons for phones

A remote control for Pons (#26): projects, the main chat and lane agent
chats, approvals, lanes (diffs, checks, land), issues, history and cost, and
push notifications. Repos stay on your Mac; the phone talks to `ponsd` over
its HTTP transport with a device token. Design notes are in `docs/SPEC.md`
under "Phone app" and "Phone pushes".

Expo SDK 58 with expo-router. Types and API calls come from
`packages/pons-client`, shared with the desktop.

## Develop

```sh
cd apps/mobile
npm install
npm run typecheck
npx expo start --web
```

Unpaired, the app shows demo data from the mock backend, so every screen
works in a browser. `npx expo start` and Expo Go show it on a phone; the QR
scanner and pushes need a real device.

Checks: `npm run typecheck`, `npx expo export --platform ios`, and in
`packages/pons-client`, `npm test` (pairing links, the event stream's
reconnects, push registration).

## OWNER SETUP

Things only the owner can do: accounts, credentials, the store. Run the
commands from `apps/mobile` unless a step says otherwise. Each block is
copy-pasteable as is.

1. Install the tools and log in to Expo (make a free account at
   https://expo.dev/signup first if you don't have one).

   ```sh
   cd apps/mobile
   npm install
   npm install --global eas-cli
   eas login
   ```

2. Pick the app identifiers. `app.json` uses `dev.pons.mobile` for both
   `ios.bundleIdentifier` and `android.package`. If that ID is taken in your
   Apple developer account, change both to one you own (for example
   `com.yourname.pons`) before the next step.

3. Create the EAS project. This writes `extra.eas.projectId` (and `owner`)
   into `app.json`; pushes need that ID. Commit the change.

   ```sh
   eas init
   ```

4. Set up iOS credentials: the distribution certificate, the provisioning
   profile and the push key (APNs). Sign in with your Apple developer account
   (paid membership needed) and let EAS generate everything. When it asks
   about push notifications, say yes so it creates the APNs key.

   ```sh
   eas credentials --platform ios
   ```

5. Android pushes (optional, skip for iPhone only): create a Firebase
   project at https://console.firebase.google.com, add an Android app with
   the package from step 2, download `google-services.json` into
   `apps/mobile`, add `"googleServicesFile": "./google-services.json"` under
   `expo.android` in `app.json`, then upload the FCM V1 service account key
   when this asks for it:

   ```sh
   eas credentials --platform android
   ```

6. Build for the App Store and send it to TestFlight. The first submit asks
   for your Apple ID and creates the App Store Connect app record.

   ```sh
   eas build --platform ios --profile production
   ```

   ```sh
   eas submit --platform ios --latest
   ```

   Then in App Store Connect → your app → TestFlight, add yourself as an
   internal tester and install from the TestFlight app on the phone.

7. Make ponsd reachable from the phone. With Tailscale (the phone and the
   Mac on the same tailnet), have ponsd listen on the Mac's tailnet address:

   ```sh
   pons daemon serve-remote --listen 100.83.123.19:7878
   ```

   (Use your Mac's own address from `tailscale ip -4`; `serve-remote
   --tailscale` from #107 will do this for you once it lands.) Plain
   `http://` is fine over the tailnet: the app allows `*.ts.net` names and
   raw IP addresses. For Cloudflare instead, point a tunnel at
   `http://localhost:7878`, keep `--listen 127.0.0.1:7878`, and use the
   tunnel's `https://` hostname as the address.

8. Check the address answers (from any device on the tailnet):

   ```sh
   curl http://arons-mac-mini.tailfa0550.ts.net:7878/v1/health
   ```

9. Pair the phone. On the Mac, open Pons → Settings → Pair a phone, check
   the address (prefilled from what ponsd reports), choose Admin to answer
   approvals from the phone, and press Create pairing code. On the phone,
   open Pons → Settings → Pair your Mac and scan it. Without the desktop app:

   ```sh
   pons remote token create --name phone --scope admin
   ```

   and type the address and token into the phone's form.

10. Turn on pushes on the phone (Settings → Push notifications), allow them,
    then send a test from the same screen. On the Mac, this lists the phone:

    ```sh
    pons remote push list
    ```

11. Later updates: bump `version` in `app.json` when the native side changes
    and repeat step 6. The build number increments itself.

## Notes

- Tokens live in the phone's keychain (expo-secure-store), one per host.
  Revoking the token on the Mac (`pons remote token revoke phone`) signs the
  phone out and stops its pushes.
- Push texts never include code, check output, file paths or chat text:
  just the kind, project, lane and counts.
- Live updates use `GET /v1/events` while the app is open; pushes cover the
  rest.
