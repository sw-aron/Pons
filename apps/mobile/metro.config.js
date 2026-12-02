// @pons/client lives outside this app (packages/pons-client) and is linked in
// by `file:`. Metro has to watch that folder and resolve through the symlink.
const path = require("path");
const { getDefaultConfig } = require("expo/metro-config");

const config = getDefaultConfig(__dirname);
const client = path.resolve(__dirname, "../../packages/pons-client");

config.watchFolders = [...(config.watchFolders ?? []), client];
config.resolver.nodeModulesPaths = [path.resolve(__dirname, "node_modules")];
config.resolver.unstable_enableSymlinks = true;

module.exports = config;
