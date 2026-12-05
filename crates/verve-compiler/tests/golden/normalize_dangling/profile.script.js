// Drop the Hong Kong node without touching the groups or rules that reference it.
function main(config) {
  config.proxies = config.proxies.filter((p) => p.name !== "hk");
  return config;
}
