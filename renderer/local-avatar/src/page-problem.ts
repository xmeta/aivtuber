/** Visible, secret-free feedback on the renderer page itself. */
export function showAvatarProblem(id: string, message: string): void {
  const box = document.createElement("div");
  box.id = id;
  box.setAttribute("role", "alert");
  box.textContent = message;
  box.style.cssText =
    "position:fixed;inset:0;display:flex;align-items:center;justify-content:center;padding:2rem;" +
    "box-sizing:border-box;text-align:center;font:600 1.25rem/1.6 system-ui,sans-serif;color:#fff;" +
    "background:rgba(160,30,30,.92)";
  document.body.append(box);
}
