function main(config) {
  config["mixed-port"] = 1234;
  config.tun = { enable: true, stack: "system" };
  config["log-level"] = "debug";
  config.custom = "kept";
  return config;
}
