const params = new URLSearchParams(location.search);

// Only load the WebGL engine for this launch URL.
if (/\.(inp|inx)$/i.test(params.get("model") ?? "")) {
  void import("./inochi").then(({ startInochiRenderer }) => startInochiRenderer(params));
} else if (params.get("model")?.endsWith(".mavatar")) {
  void import("./mesh").then(({ startMeshRenderer }) => startMeshRenderer(params));
} else {
  void import("./main");
}
