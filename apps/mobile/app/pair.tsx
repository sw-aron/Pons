// Add a host: scan the QR code from the Mac's Settings → Pair a phone, open
// a `pons://pair?...` link (which lands here with the fields filled in), or
// type the address and token. The connection is tried before anything is
// saved; the token goes to the keychain.
import { accessHeaders, checkPairing, errorText, parsePairingUrl, remoteClient, remoteHealth, type Pairing } from "@pons/client";
import { CameraView, useCameraPermissions } from "expo-camera";
import { useLocalSearchParams, useRouter } from "expo-router";
import { useEffect, useRef, useState } from "react";
import { Platform, StyleSheet, Text, TextInput, View } from "react-native";
import { Screen } from "../components/Screen";
import { Banner, Button, ErrorBox, Label } from "../components/ui";
import { addHost, setActiveHostId } from "../lib/hosts";
import { useSession } from "../lib/session";
import { mono, space, useTheme } from "../lib/theme";

type Params = { url?: string; token?: string; name?: string; cf_id?: string; cf_secret?: string };

export default function Pair() {
  const t = useTheme();
  const router = useRouter();
  const session = useSession();
  const params = useLocalSearchParams<Params>();
  const [url, setUrl] = useState(params.url ?? "");
  const [token, setToken] = useState(params.token ?? "");
  const [label, setLabel] = useState("");
  const [cfId, setCfId] = useState(params.cf_id ?? "");
  const [cfSecret, setCfSecret] = useState(params.cf_secret ?? "");
  const [showCf, setShowCf] = useState(!!params.cf_id);
  const [scanning, setScanning] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [permission, requestPermission] = useCameraPermissions();
  const scanned = useRef(false);
  const fromLink = !!(params.url && params.token);

  const connect = async (p: Pairing) => {
    setBusy(true);
    setError(null);
    try {
      const pairing = checkPairing(p);
      const headers = accessHeaders(pairing);
      await remoteHealth(pairing.url, { headers });
      const me = await remoteClient(pairing.url, pairing.token, { headers }).whoami();
      const host = await addHost({ ...pairing, name: pairing.name ?? me.name }, label);
      await setActiveHostId(host.id);
      await session.reloadHosts();
      router.replace("/");
    } catch (e) {
      setError(errorText(e));
    } finally {
      setBusy(false);
    }
  };

  // Opened from a pairing link: connect straight away.
  useEffect(() => {
    if (fromLink) void connect({ url: params.url!, token: params.token!, name: params.name ?? null, cfId: params.cf_id ?? null, cfSecret: params.cf_secret ?? null });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [fromLink]);

  const onScan = (data: string) => {
    if (scanned.current) return;
    try {
      const p = parsePairingUrl(data);
      scanned.current = true;
      setScanning(false);
      setUrl(p.url);
      setToken(p.token);
      void connect(p);
    } catch (e) {
      setError(errorText(e));
    }
  };

  const startScan = async () => {
    setError(null);
    scanned.current = false;
    if (!permission?.granted) {
      const r = await requestPermission();
      if (!r.granted) {
        setError("Pons needs the camera to scan the code. You can type the address and token instead.");
        return;
      }
    }
    setScanning(true);
  };

  const input = [s.input, { color: t.text, backgroundColor: t.raised, borderColor: t.border }];
  return (
    <Screen>
      <Text style={[s.lead, { color: t.text2 }]}>
        On your Mac, open Pons → Settings → Pair a phone, choose the access, and scan the code here. The address is how this phone reaches the Mac:
        a Tailscale name like http://my-mac.tailnet.ts.net:7878, or a Cloudflare hostname.
      </Text>

      {scanning ? (
        <View style={[s.camera, { borderColor: t.border }]}>
          <CameraView
            style={StyleSheet.absoluteFill}
            facing="back"
            barcodeScannerSettings={{ barcodeTypes: ["qr"] }}
            onBarcodeScanned={({ data }) => onScan(data)}
          />
        </View>
      ) : null}
      <View style={s.row}>
        {Platform.OS !== "web" &&
          (scanning ? (
            <Button title="Stop scanning" kind="ghost" onPress={() => setScanning(false)} />
          ) : (
            <Button title="Scan QR code" kind="primary" onPress={() => void startScan()} disabled={busy} />
          ))}
      </View>
      {busy && <Banner>Connecting…</Banner>}
      {error && <ErrorBox message={error} />}

      <Label>Or type it</Label>
      <View style={s.form}>
        <Text style={[s.field, { color: t.text2 }]}>Address</Text>
        <TextInput
          style={input}
          value={url}
          onChangeText={setUrl}
          placeholder="http://my-mac.tailnet.ts.net:7878"
          placeholderTextColor={t.text3}
          autoCapitalize="none"
          autoCorrect={false}
          keyboardType="url"
        />
        <Text style={[s.field, { color: t.text2 }]}>Device token (pons remote token create)</Text>
        <TextInput
          style={[input, { fontFamily: mono, fontSize: 13 }]}
          value={token}
          onChangeText={setToken}
          placeholder="pons_…"
          placeholderTextColor={t.text3}
          autoCapitalize="none"
          autoCorrect={false}
          secureTextEntry
        />
        <Text style={[s.field, { color: t.text2 }]}>Name for this host (optional)</Text>
        <TextInput style={input} value={label} onChangeText={setLabel} placeholder="Work Mac" placeholderTextColor={t.text3} />
        {showCf ? (
          <>
            <Text style={[s.field, { color: t.text2 }]}>Cloudflare Access client id</Text>
            <TextInput style={input} value={cfId} onChangeText={setCfId} autoCapitalize="none" autoCorrect={false} />
            <Text style={[s.field, { color: t.text2 }]}>Cloudflare Access client secret</Text>
            <TextInput style={input} value={cfSecret} onChangeText={setCfSecret} autoCapitalize="none" autoCorrect={false} secureTextEntry />
          </>
        ) : (
          <Button title="The host is behind Cloudflare Access" kind="ghost" onPress={() => setShowCf(true)} style={s.start} />
        )}
        <Button
          title="Connect"
          kind="primary"
          busy={busy}
          disabled={busy || !url.trim() || !token.trim()}
          onPress={() => void connect({ url, token, name: null, cfId: cfId || null, cfSecret: cfSecret || null })}
        />
      </View>
    </Screen>
  );
}

const s = StyleSheet.create({
  lead: { fontSize: 14, lineHeight: 20 },
  row: { flexDirection: "row", gap: space.md, marginTop: space.md },
  camera: { height: 280, borderRadius: 14, overflow: "hidden", borderWidth: StyleSheet.hairlineWidth, marginTop: space.md },
  form: { gap: space.sm },
  field: { fontSize: 13, fontWeight: "500", marginTop: space.xs },
  input: { borderWidth: StyleSheet.hairlineWidth, borderRadius: 10, paddingHorizontal: space.md, paddingVertical: 10, fontSize: 15 },
  start: { alignSelf: "flex-start" },
});
