const params = new URLSearchParams(location.search);

// Only load the WebGL engine for this launch URL.
if (params.get("model")?.endsWith(".mavatar")) {
  void import("./mesh").then(({ startMeshRenderer }) => startMeshRenderer(params));
} else {
  void import("./main");
}
