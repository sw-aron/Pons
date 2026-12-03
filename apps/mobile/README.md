# Pons for phones

A remote control for Pons (#26): projects, the main chat and lane agent
chats, approvals, lanes (diffs, checks, land), issues, history and cost, and
push notifications. Repos stay on your Mac; the phone talks to `ponsd` over
its HTTP transport with a device token. Design notes are in `docs/SPEC.md`
under "Phone app" and "Phone pushes".

Expo SDK 58 with expo-router. Types and API calls come from
`packages/pons-client`, shared with the desktop.

## Install on your iPhone (no App Store)

Build the app on your Mac and put it straight onto your iPhone over a USB
cable. No App Store, no TestFlight. You need a Mac with Xcode and this repo,
and the commands run from `apps/mobile`.

Pick a bundle identifier you own, like `com.yourname.pons`. Apple won't let
two teams use the same one, and `dev.pons.mobile` may already be taken.
`PONS_BUNDLE_ID` sets it for the build.

Get the phone ready (both paths):

1. Plug the iPhone into the Mac and tap Trust on the phone.
2. Open Xcode once with the phone plugged in, then on the phone turn on
   Settings › Privacy & Security › Developer Mode. The phone restarts;
   confirm Turn On after it comes back. (The switch only shows up after the
   phone has been connected to Xcode.)

### With a free Apple ID

Free, but the install expires after 7 days and pushes don't work (a free
"Personal Team" can't sign the push entitlement). `PONS_FREE_SIGNING=1`
builds without it; the app works as usual and the push switch in Settings
is greyed out.

1. In Xcode › Settings › Accounts, press + and add your Apple ID.

2. Generate the iOS project:

   ```sh
   cd apps/mobile
   npm install
   export PONS_FREE_SIGNING=1
   export PONS_BUNDLE_ID=com.yourname.pons
   npx expo prebuild --platform ios --clean
   ```

3. Open it in Xcode once to set up signing:

   ```sh
   xed ios
   ```

   Select the Pons project › Pons target › Signing & Capabilities, tick
   Automatically manage signing, and pick your name (Personal Team) as the
   Team. Xcode makes the signing certificate. Close Xcode.

4. Build and install, from the same terminal (the two `export` lines must
   still be set):

   ```sh
   npx expo run:ios --device --configuration Release
   ```

   Pick your iPhone from the list (and your team, if it asks). The Release build has the JavaScript
   inside, so the app runs without the Mac's dev server.

5. The first launch says "Untrusted Developer". On the phone, open
   Settings › General › VPN & Device Management, tap your Apple ID under
   Developer App and tap Trust.

After 7 days the app stops opening. Plug the phone in and run step 4 again
(with the same `export` lines) to reinstall; your pairing stays.

### With a paid Apple Developer account ($99/year)

Pushes work and the install lasts a year (until the provisioning profile
expires). Same steps as the free path, without `PONS_FREE_SIGNING`:

1. In Xcode › Settings › Accounts, add the Apple ID that's in the developer
   program.

2. Generate the iOS project. `unset` clears the free switch if you set it
   earlier in this terminal.

   ```sh
   cd apps/mobile
   npm install
   unset PONS_FREE_SIGNING
   export PONS_BUNDLE_ID=com.yourname.pons
   npx expo prebuild --platform ios --clean
   ```

3. Set the team once:

   ```sh
   xed ios
   ```

   In Signing & Capabilities pick your developer team (not Personal Team).
   Xcode registers the phone and the bundle identifier for you. Close Xcode.

4. Build and install:

   ```sh
   npx expo run:ios --device --configuration Release
   ```

5. For pushes, the app needs an EAS project id and an APNs key (pushes go
   through Expo's push service). Once:

   ```sh
   npm install --global eas-cli
   eas login
   eas init
   eas credentials --platform ios
   ```

   `eas init` writes the project id into `app.json` (commit it); in
   `eas credentials` say yes to the push key. Then repeat steps 2 to 4 and
   turn pushes on in the app (Settings › Push notifications).

Instead of building on the Mac, EAS can build an ad hoc install in the
cloud. Register the phone first (open the link it gives you on the phone and
install the profile), then build with the `preview` profile, which is ad hoc
(internal distribution) for real devices. The `development` profile in
`eas.json` builds for the simulator only.

```sh
eas device:create
```

```sh
eas build --platform ios --profile preview
```

Open the build's link on the phone (or scan its QR code) to install it.

## Pair the phone with your Mac

1. Make ponsd reachable from the phone. With Tailscale (the phone and the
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

2. Check the address answers (from any device on the tailnet):

   ```sh
   curl http://arons-mac-mini.tailfa0550.ts.net:7878/v1/health
   ```

3. On the Mac, open Pons › Settings › Pair a phone, check the address
   (prefilled from what ponsd reports), choose Admin to answer approvals
   from the phone, and press Create pairing code. On the phone, open Pons ›
   Settings › Pair your Mac and scan the QR code. Without the desktop app:

   ```sh
   pons remote token create --name phone --scope admin
   ```

   and type the address and token into the phone's form.

4. Pushes (paid account builds only): on the phone, Settings › Push
   notifications, allow them, then send a test from the same screen. On the
   Mac, this lists the phone:

   ```sh
   pons remote push list
   ```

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

`app.config.js` wraps `app.json`. With `PONS_FREE_SIGNING` and
`PONS_BUNDLE_ID` unset the config is exactly `app.json`; see the install
section above for what they change. `npx expo prebuild` writes `ios/` and
`android/`, which are gitignored: don't commit them.

## Optional: App Store and TestFlight (EAS)

Only if you want to ship through TestFlight or the App Store instead of
installing over the cable. Needs a paid Apple developer account. Run the
commands from `apps/mobile`. Each block is copy-pasteable as is.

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
   and let EAS generate everything. When it asks about push notifications,
   say yes so it creates the APNs key.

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

   Then in App Store Connect › your app › TestFlight, add yourself as an
   internal tester and install from the TestFlight app on the phone.

7. Pair the phone as above.

8. Later updates: bump `version` in `app.json` when the native side changes
   and repeat step 6. The build number increments itself.

## Notes

- Tokens live in the phone's keychain (expo-secure-store), one per host.
  Revoking the token on the Mac (`pons remote token revoke phone`) signs the
  phone out and stops its pushes.
- Push texts never include code, check output, file paths or chat text:
  just the kind, project, lane and counts.
- Live updates use `GET /v1/events` while the app is open; pushes cover the
  rest.
