(() => {
  "use strict";

  const MAX_CODE_LEN = 4096;
  const headline = document.getElementById("headline");
  const subtext = document.getElementById("subtext");
  const inviteMeta = document.getElementById("inviteMeta");
  const metaGame = document.getElementById("metaGame");
  const metaRoom = document.getElementById("metaRoom");
  const metaTransport = document.getElementById("metaTransport");
  const codeBox = document.getElementById("codeBox");
  const codeText = document.getElementById("codeText");
  const openAppBtn = document.getElementById("openAppBtn");
  const copyCodeBtn = document.getElementById("copyCodeBtn");
  const statusLine = document.getElementById("statusLine");

  function extractCode(rawHash) {
    const clean = String(rawHash || "").replace(/^#/, "").trim();
    if (!clean || clean.length > MAX_CODE_LEN + 64) return "";
    const match = clean.match(/localmulti:\/\/join\/(LM-[A-Za-z0-9_-]{8,})|(LM-[A-Za-z0-9_-]{8,})/i);
    const found = match ? (match[1] || match[2] || "") : "";
    if (!found || found.length > MAX_CODE_LEN) return "";
    return found;
  }

  function decodePayload(code) {
    try {
      const b64 = code.slice(3).replace(/-/g, "+").replace(/_/g, "/");
      const pad = b64.length % 4 === 0 ? "" : "=".repeat(4 - (b64.length % 4));
      const binary = atob(b64 + pad);
      const bytes = new Uint8Array(binary.length);
      for (let i = 0; i < binary.length; i += 1) {
        bytes[i] = binary.charCodeAt(i);
      }
      const json = new TextDecoder("utf-8").decode(bytes);
      const parsed = JSON.parse(json);
      return parsed && typeof parsed === "object" ? parsed : null;
    } catch {
      return null;
    }
  }

  function setStatus(message, isError) {
    statusLine.textContent = message || "";
    statusLine.classList.toggle("error", Boolean(isError));
  }

  const code = extractCode(window.location.hash);
  if (!code) {
    headline.textContent = "Код приглашения не найден";
    subtext.textContent =
      "Проверьте ссылку от друга — она должна содержать код формата #LM-… или скачайте последнюю версию LocalMulti.";
    setStatus("В адресе отсутствует корректный код приглашения.", true);
    return;
  }

  const deepLink = `localmulti://join/${code}`;
  const payload = decodePayload(code);
  if (payload) {
    metaGame.textContent = typeof payload.gameName === "string" && payload.gameName ? payload.gameName : "Игра LocalMulti";
    metaRoom.textContent = typeof payload.roomName === "string" && payload.roomName ? payload.roomName : "Локальная комната";
    if (payload.tunnelProvider === "iroh" || payload.tunnelTicket) {
      metaTransport.textContent = "Встроенный P2P (iroh)";
    } else if (payload.portholeCode) {
      metaTransport.textContent = "Porthole (standalone)";
    } else {
      metaTransport.textContent = "Прямое подключение (LAN / VPN)";
    }
    inviteMeta.classList.remove("hidden");
  }

  codeText.textContent = code;
  codeText.title = code;
  codeBox.classList.remove("hidden");

  openAppBtn.setAttribute("href", deepLink);
  openAppBtn.classList.remove("hidden");
  copyCodeBtn.classList.remove("hidden");

  copyCodeBtn.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(code);
      setStatus("Код LM-… скопирован — вставьте его в LocalMulti.", false);
    } catch {
      setStatus("Не удалось скопировать автоматически — выделите код выше вручную.", true);
    }
  });

  const isPreview = new URLSearchParams(window.location.search).get("preview") === "1";
  if (!isPreview) {
    setStatus("Запускаем LocalMulti…", false);
    window.setTimeout(() => {
      window.location.assign(deepLink);
    }, 120);
  }
})();
