import { pairWebStream } from "/panel/shared.js";

const retry = document.getElementById("player-retry");
const repair = document.getElementById("player-repair");
const help = document.getElementById("player-help");
retry.addEventListener("click", () => location.reload());

repair.addEventListener("click", async () => {
  const host = document.body.dataset.host;
  if (!host || repair.disabled) return;
  repair.disabled = retry.disabled = true;
  help.textContent = "正在修复网页串流配对…";
  try {
    await pairWebStream(host);
    location.reload();
  } catch (error) {
    help.textContent = error.message;
    repair.disabled = retry.disabled = false;
  }
});
