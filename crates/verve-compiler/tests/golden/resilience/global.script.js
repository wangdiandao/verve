function main(config) {
  console.log("global script starts");
  config["from-global-script"] = true;
  throw new Error("global script is broken");
}
