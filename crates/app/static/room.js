(() => {
  "use strict";

  const HEX64 = /^[0-9a-f]{64}$/;
  const page = () => document.body.dataset.page || "";
  const token = () => {
    if (document.body.dataset.token) return document.body.dataset.token;
    const match = /^\/r\/([^/]+)/.exec(location.pathname);
    return match ? match[1] : "";
  };
  const one = (sel, root = document) => root.querySelector(sel);
  const all = (sel, root = document) => Array.from(root.querySelectorAll(sel));

  function storageKey() {
    const tok = token();
    return tok ? "oe:key:" + tok.slice(0, 16) : null;
  }

  function partyTokenStorageKey() {
    const tok = token();
    return tok ? "oe:pt:" + tok.slice(0, 16) : null;
  }

  function extractKeyFromHash(rawHash) {
    const cleaned = (rawHash || "").replace(/^#/, "");
    if (HEX64.test(cleaned)) return cleaned;
    const match = /(?:^|&)k=([0-9a-f]{64})(?:&|$)/.exec(cleaned);
    return match ? match[1] : null;
  }

  function extractPartyTokenFromHash(rawHash) {
    const cleaned = (rawHash || "").replace(/^#/, "");
    const match = /(?:^|&)pt=([^&]+)(?:&|$)/.exec(cleaned);
    if (!match) return null;
    try {
      return decodeURIComponent(match[1]);
    } catch {
      return null;
    }
  }

  function readSavedKey() {
    const sk = storageKey();
    if (!sk) return null;
    try {
      const val = sessionStorage.getItem(sk);
      return val && HEX64.test(val) ? val : null;
    } catch {
      return null;
    }
  }

  function saveKey(roomKey) {
    const sk = storageKey();
    if (!sk || !roomKey || !HEX64.test(roomKey)) return;
    try {
      sessionStorage.setItem(sk, roomKey);
    } catch {
    }
  }

  function clearSavedKey() {
    const sk = storageKey();
    if (!sk) return;
    try {
      sessionStorage.removeItem(sk);
    } catch {
    }
  }

  function readSavedPartyToken() {
    const sk = partyTokenStorageKey();
    if (!sk) return null;
    try {
      const val = sessionStorage.getItem(sk);
      return val && val.length > 0 ? val : null;
    } catch {
      return null;
    }
  }

  function savePartyToken(partyToken) {
    const sk = partyTokenStorageKey();
    if (!sk || !partyToken) return;
    try {
      sessionStorage.setItem(sk, partyToken);
    } catch {
    }
  }

  function clearSavedPartyToken() {
    const sk = partyTokenStorageKey();
    if (!sk) return;
    try {
      sessionStorage.removeItem(sk);
    } catch {
    }
  }

  function activeRoomKey() {
    const fromHash = extractKeyFromHash(location.hash);
    if (fromHash) {
      saveKey(fromHash);
      return fromHash;
    }
    return readSavedKey();
  }

  function setError(boxSel, textSel, message) {
    const box = one(boxSel);
    const text = one(textSel);
    if (text) text.textContent = message;
    if (box) box.hidden = !message;
  }

  function syncKeyState() {
    const key = activeRoomKey();
    if (key && extractKeyFromHash(location.hash)) {
      history.replaceState(null, "", location.pathname + location.search);
    }
    const missing = one("[data-missing-key]");
    if (missing) missing.hidden = Boolean(key);
    for (const el of all("[data-needs-key]")) {
      el.disabled = !key;
    }
  }

  async function postJson(url, payload) {
    const res = await fetch(url, {
      method: "POST",
      cache: "no-store",
      headers: {
        "content-type": "application/json",
        accept: "application/json",
      },
      body: JSON.stringify(payload),
    });
    const data = await res.json().catch(() => ({}));
    return { res, data };
  }

  async function handleConsent(button) {
    const key = activeRoomKey();
    if (!key) {
      syncKeyState();
      return;
    }
    setError("[data-action-error]", "[data-action-error-text]", "");
    const buttons = all("[data-action]");
    for (const b of buttons) b.disabled = true;
    saveKey(key);

    const contactInput = one('input[name="contact_channel"]');
    const contactChannel = contactInput ? contactInput.value.trim() : "";

    try {
      const { res, data } = await postJson("/r/" + token() + "/consent", {
        room_key: key,
        contact_channel: contactChannel || null,
      });
      if (res.ok && data.redirect_url) {
        const dest =
          data.status === "ENCLAVE_REDIRECT" && !data.redirect_url.includes("#")
            ? data.redirect_url + "#k=" + key
            : data.redirect_url;
        location.assign(dest);
        return;
      }
      const msg = data.error === "invalid_room_key"
        ? "방 암호화 키가 일치하지 않아요. AI 에이전트가 보낸 원래 링크를 다시 열어 주세요."
        : data.error === "enclave_unavailable"
          ? "간편인증 보안 영역에 연결하지 못했어요. 잠시 후 다시 시도해 주세요."
          : "승인을 처리하지 못했어요. 잠시 후 다시 시도해 주세요.";
      setError("[data-action-error]", "[data-action-error-text]", msg);
    } catch {
      setError("[data-action-error]", "[data-action-error-text]", "네트워크 연결이 끊겼어요. 다시 시도해 주세요.");
    }
    for (const b of buttons) b.disabled = false;
    syncKeyState();
  }

  async function handleDecline() {
    setError("[data-action-error]", "[data-action-error-text]", "");
    const buttons = all("[data-action]");
    for (const b of buttons) b.disabled = true;
    try {
      const { res, data } = await postJson("/r/" + token() + "/decline", {});
      clearSavedKey();
      clearSavedPartyToken();
      if (res.ok && data.redirect_url) {
        location.assign(data.redirect_url);
        return;
      }
      setError("[data-action-error]", "[data-action-error-text]", "거절 처리를 완료하지 못했어요.");
    } catch {
      setError("[data-action-error]", "[data-action-error-text]", "네트워크 연결이 끊겼어요.");
    }
    for (const b of buttons) b.disabled = false;
    syncKeyState();
  }

  async function handleDisclose() {
    const key = activeRoomKey();
    if (!key) {
      syncKeyState();
      return;
    }
    setError("[data-action-error]", "[data-action-error-text]", "");
    const buttons = all("[data-action]");
    for (const b of buttons) b.disabled = true;
    try {
      const { res, data } = await postJson("/r/" + token() + "/disclose", {
        room_key: key,
      });
      if (res.ok && data.redirect_url) {
        location.assign(data.redirect_url);
        return;
      }
      setError("[data-action-error]", "[data-action-error-text]", "공개 처리에 실패했어요. 원래 링크에서 다시 시도해 주세요.");
    } catch {
      setError("[data-action-error]", "[data-action-error-text]", "네트워크 연결이 끊겼어요.");
    }
    for (const b of buttons) b.disabled = false;
    syncKeyState();
  }

  async function handleReverify() {
    const key = activeRoomKey();
    if (!key) {
      syncKeyState();
      return;
    }
    setError("[data-action-error]", "[data-action-error-text]", "");
    const buttons = all("[data-action]");
    for (const b of buttons) b.disabled = true;
    saveKey(key);
    try {
      const { res, data } = await postJson("/r/" + token() + "/reverify-start", {
        room_key: key,
      });
      if (res.ok && data.redirect_url) {
        const dest =
          data.status === "ENCLAVE_REDIRECT" && !data.redirect_url.includes("#")
            ? data.redirect_url + "#k=" + key
            : data.redirect_url;
        location.assign(dest);
        return;
      }
      setError("[data-action-error]", "[data-action-error-text]", "재인증을 시작하지 못했어요. 잠시 후 다시 시도해 주세요.");
    } catch {
      setError("[data-action-error]", "[data-action-error-text]", "네트워크 연결이 끊겼어요.");
    }
    for (const b of buttons) b.disabled = false;
    syncKeyState();
  }

  async function handleRefreshToken(button) {
    button.disabled = true;
    const status = one("[data-refresh-status]");
    try {
      const { res, data } = await postJson("/r/" + token() + "/report/refresh", {});
      if (res.ok && data.ok) {
        if (status) {
          status.textContent = "검증 토큰 유효기간이 갱신되었어요 (" + (data.expires_at_display || "24시간 연장") + ").";
          status.hidden = false;
        }
      } else if (status) {
        status.textContent = "토큰을 갱신하지 못했어요. 잠시 후 다시 시도해 주세요.";
        status.hidden = false;
      }
    } catch {
      if (status) {
        status.textContent = "네트워크 연결이 끊겼어요.";
        status.hidden = false;
      }
    }
    button.disabled = false;
  }

  async function handleReturnPage() {
    if (document.body.dataset.returnError === "true") {
      activeRoomKey();
      if (location.hash) {
        history.replaceState(null, "", location.pathname + location.search);
      }
      return;
    }
    const loading = one("[data-return-loading]");
    const noKey = one("[data-return-no-key]");
    const errBox = one("[data-return-error]");
    const errBody = one("[data-return-error-body]");

    const partyToken = extractPartyTokenFromHash(location.hash);
    const savedKey = activeRoomKey();
    history.replaceState(null, "", location.pathname + location.search);

    if (!savedKey) {
      if (partyToken) savePartyToken(partyToken);
      if (loading) loading.hidden = true;
      if (noKey) noKey.hidden = false;
      return;
    }

    const effectivePartyToken = partyToken || readSavedPartyToken();
    if (!effectivePartyToken) {
      if (loading) loading.hidden = true;
      if (errBody) errBody.textContent = "검증 토큰이 전달되지 않았어요. 동의 화면에서 다시 진행해 주세요.";
      if (errBox) errBox.hidden = false;
      return;
    }

    clearSavedPartyToken();
    try {
      const { res, data } = await postJson("/r/" + token() + "/verified-submit", {
        room_key: savedKey,
        party_token: effectivePartyToken,
      });
      if (res.ok && data.redirect_url) {
        location.replace(data.redirect_url);
        return;
      }
      if (loading) loading.hidden = true;
      if (errBody) {
        errBody.textContent = data.error === "invalid_room_key"
          ? "방 암호화 키가 일치하지 않아요. AI 에이전트가 보낸 원래 링크를 다시 열어 주세요."
          : "검증 결과를 반영하지 못했어요. 다시 시도해 주세요.";
      }
      if (errBox) errBox.hidden = false;
    } catch {
      if (loading) loading.hidden = true;
      if (errBody) errBody.textContent = "네트워크 연결이 끊겼어요. 다시 시도해 주세요.";
      if (errBox) errBox.hidden = false;
    }
  }

  async function recoverSavedPartyToken() {
    const key = activeRoomKey();
    const partyToken = readSavedPartyToken();
    if (!key || !partyToken) return false;
    clearSavedPartyToken();
    const buttons = all("[data-action]");
    for (const b of buttons) b.disabled = true;
    try {
      const { res, data } = await postJson("/r/" + token() + "/verified-submit", {
        room_key: key,
        party_token: partyToken,
      });
      if (res.ok && data.redirect_url) {
        location.replace(data.redirect_url);
        return true;
      }
      const msg = data.error === "invalid_room_key"
        ? "방 암호화 키가 일치하지 않아요. AI 에이전트가 보낸 원래 링크를 다시 열어 주세요."
        : "이전 간편인증 결과를 복구하지 못했어요. 다시 인증을 진행해 주세요.";
      setError("[data-action-error]", "[data-action-error-text]", msg);
    } catch {
      setError("[data-action-error]", "[data-action-error-text]", "네트워크 연결이 끊겼어요. 다시 시도해 주세요.");
    }
    for (const b of buttons) b.disabled = false;
    syncKeyState();
    return false;
  }

  async function handleReportPage() {
    if (document.body.dataset.sealedHandoff === "true") {
      const key = activeRoomKey();
      if (location.hash) {
        history.replaceState(null, "", location.pathname + location.search);
      }
      if (key) {
        try {
          const { res, data } = await postJson("/r/" + token() + "/report/unseal", {
            room_key: key,
          });
          if (res.ok && data.ok) {
            clearSavedKey();
            clearSavedPartyToken();
            location.replace(location.pathname);
            return;
          }
        } catch {
        }
      }
      clearSavedPartyToken();
      return;
    }
    if (location.hash) {
      history.replaceState(null, "", location.pathname + location.search);
    }
    clearSavedKey();
    clearSavedPartyToken();
  }

  function startStatusPoll() {
    const initialStatus = document.body.dataset.status || "";
    let stopped = false;
    const pollOnce = async () => {
      if (stopped) return;
      try {
        const res = await fetch("/api/r/" + token() + "/status", { cache: "no-store" });
        if (res.ok) {
          const data = await res.json().catch(() => ({}));
          if (data.status && data.status !== initialStatus && data.redirect_url) {
            stopped = true;
            location.replace(data.redirect_url);
            return;
          }
        }
      } catch {
      }
      if (!stopped) window.setTimeout(pollOnce, document.hidden ? 5000 : 2000);
    };
    window.setTimeout(pollOnce, 2000);
  }

  document.addEventListener("click", (event) => {
    const target = event.target.closest("[data-action]");
    if (!target || target.disabled) return;
    const action = target.dataset.action;
    if (action === "consent") handleConsent(target);
    else if (action === "decline") handleDecline();
    else if (action === "disclose") handleDisclose();
    else if (action === "reverify") handleReverify();
    else if (action === "refresh-token") handleRefreshToken(target);
  });

  function init() {
    const cur = page();
    if (cur === "expired") {
      if (location.hash) {
        history.replaceState(null, "", location.pathname + location.search);
      }
      clearSavedKey();
      clearSavedPartyToken();
      return;
    }
    if (cur === "report") {
      handleReportPage();
      return;
    }
    if (cur === "return") {
      handleReturnPage();
      return;
    }
    if (cur === "checkout") {
      const key = activeRoomKey();
      if (key && extractKeyFromHash(location.hash)) {
        history.replaceState(null, "", location.pathname + location.search);
      }
      return;
    }
    if (cur === "consent" || cur === "hold") {
      syncKeyState();
      if (readSavedPartyToken() && activeRoomKey()) {
        recoverSavedPartyToken();
        return;
      }
    }
    if (cur === "waiting") {
      const key = activeRoomKey();
      if (key && extractKeyFromHash(location.hash)) {
        history.replaceState(null, "", location.pathname + location.search);
      }
    }
    if (cur === "waiting" || (cur === "hold" && document.body.dataset.flagged !== "true")) {
      startStatusPoll();
    }
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();
})();
