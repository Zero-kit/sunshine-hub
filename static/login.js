"use strict";

const form = document.getElementById("login-form");
const message = document.getElementById("login-message");
const button = form.querySelector("button");
const next = new URLSearchParams(location.search).get("next") || "";
const destination = /^\/watch\/(?:desktop\/[\w.-]+|stream\.html)(?:\?[^\r\n]*)?$/.test(next)
  ? next
  : "/";

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  button.disabled = true;
  button.textContent = "登录中…";
  message.textContent = "";
  try {
    const response = await fetch("/api/login", {
      method: "POST",
      headers: { "Content-Type": "application/json", "X-Hub-Request": "1" },
      body: JSON.stringify(Object.fromEntries(new FormData(form))),
    });
    if (response.ok) {
      form.reset();
      location.replace(destination);
      return;
    }
    const error = await response.json();
    message.textContent = error.error || "登录失败，请稍后重试。";
    if (response.status === 401) {
      form.elements.password.value = "";
      form.elements.password.focus();
    }
  } catch {
    message.textContent = "暂时无法连接 Hub，请稍后重试。";
  } finally {
    button.disabled = false;
    button.textContent = "登录";
  }
});
