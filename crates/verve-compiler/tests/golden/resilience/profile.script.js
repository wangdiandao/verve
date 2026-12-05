function main(config, name) {
  console.log("profile script for", name);
  config.rules.unshift("DOMAIN-SUFFIX,script.example,Proxy");
  return config;
}
