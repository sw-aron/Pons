// Wraps app.json. Two switches for installing straight onto your own iPhone
// (see "Install on your iPhone" in README.md):
//
//   PONS_FREE_SIGNING=1  build for a free Apple ID ("Personal Team"), which
//                        can't sign the push entitlement: leaves out
//                        aps-environment, and the app skips pushes.
//   PONS_BUNDLE_ID=...   use your own bundle identifier (dev.pons.mobile may
//                        already be registered to someone else).
//
// With neither set, the config is exactly app.json.

const on = (v) => v === "1" || v === "true" || v === "yes";

module.exports = ({ config }) => {
  const freeSigning = on(process.env.PONS_FREE_SIGNING ?? "");
  const bundleId = (process.env.PONS_BUNDLE_ID ?? "").trim();
  if (!freeSigning && !bundleId) return config;

  const next = { ...config, ios: { ...config.ios }, extra: { ...config.extra } };
  if (bundleId) next.ios.bundleIdentifier = bundleId;
  if (freeSigning) {
    next.plugins = (config.plugins ?? []).map((p) => {
      const name = Array.isArray(p) ? p[0] : p;
      if (name !== "expo-notifications") return p;
      const props = Array.isArray(p) ? (p[1] ?? {}) : {};
      return ["expo-notifications", { ...props, enableRemoteNotifications: false }];
    });
    next.extra.pushUnavailable = true;
  }
  return next;
};
