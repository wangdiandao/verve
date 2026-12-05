function main(config) {
  config.order.push("profile-script");
  config.rules.push("DOMAIN-SUFFIX,profile-script.example,DIRECT");
  return config;
}
