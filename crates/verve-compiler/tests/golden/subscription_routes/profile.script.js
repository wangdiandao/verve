function main(config) {
  const work = config["proxy-groups"].find(group => group.name === "Work");
  work.proxies.unshift("Home");
  config.rules.unshift("DOMAIN,mail.work.example.org,Home");
  config["mixed-port"] = 8888;
  return config;
}
