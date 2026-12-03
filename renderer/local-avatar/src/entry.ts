import { FRAMING_PREVIEW } from "./framing";
import { showAvatarProblem } from "./page-problem";

const params = new URLSearchParams(location.search);

// Only load the WebGL engine for this launch URL.
if (params.get("model")?.endsWith(".mavatar")) {
  if (params.get(FRAMING_PREVIEW) === "1") {
    showAvatarProblem("framing-problem", "構図プレビューを使うには、VRMモデルを選択してください。");
  } else {
    void import("./mesh").then(({ startMeshRenderer }) => startMeshRenderer(params));
  }
} else {
  void import("./main");
}
