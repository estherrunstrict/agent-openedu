(() => {
  "use strict";

  const DEFAULT_SLOT_MASK = [1835008, 1835008, 0];
  const HEX64 = /^[0-9a-f]{64}$/;
  const page = () => document.body.dataset.page;
  const sessionId = () => document.body.dataset.session;
  const side = () => document.body.dataset.side || "seeker";
  const one = (sel, root = document) => root.querySelector(sel);

  function ekStorageKey() {
    const sid = sessionId();
    return sid ? "oe:ek:" + sid.slice(0, 16) : null;
  }

  function extractKeyFromHash(rawHash) {
    const cleaned = (rawHash || "").replace(/^#/, "");
    if (HEX64.test(cleaned)) return cleaned;
    const match = /(?:^|&)k=([0-9a-f]{64})(?:&|$)/.exec(cleaned);
    return match ? match[1] : null;
  }

  function captureHashKey() {
    const fromHash = extractKeyFromHash(window.location.hash);
    if (fromHash) {
      const sk = ekStorageKey();
      if (sk) {
        try {
          window.sessionStorage.setItem(sk, fromHash);
        } catch {
        }
      }
    }
    if (window.location.hash) {
      window.history.replaceState(null, "", window.location.pathname + window.location.search);
    }
  }

  function takeSavedKey() {
    let saved = extractKeyFromHash(window.location.hash);
    const sk = ekStorageKey();
    if (sk) {
      try {
        const stored = window.sessionStorage.getItem(sk);
        window.sessionStorage.removeItem(sk);
        if (!saved && stored && HEX64.test(stored)) {
          saved = stored;
        }
      } catch {
      }
    }
    return saved;
  }

  function setError(form, name, message) {
    const box = one('[data-field="' + name + '"]', form);
    const text = one('[data-error-for="' + name + '"]', form);
    const hasErr = Boolean(message);
    if (box) box.classList.toggle("has-error", hasErr);
    if (text) {
      text.hidden = !hasErr;
      if (hasErr) text.textContent = message;
    }
  }

  function showBox(sel, textSel, message) {
    const box = one(sel);
    const text = one(textSel);
    if (text) text.textContent = message;
    if (box) box.hidden = false;
  }

  function returnWithError(returnUrl, reason) {
    if (returnUrl) {
      const savedKey = takeSavedKey();
      const frag = savedKey ? "#k=" + savedKey : "";
      window.location.replace(
        returnUrl + "?e=" + encodeURIComponent(reason || "provider_error") + frag
      );
      return true;
    }
    return false;
  }

  function parseBirthDate(raw) {
    const digits = raw.replace(/[^0-9]/g, "");
    if (digits.length !== 8) return null;
    const year = Number(digits.slice(0, 4));
    const month = Number(digits.slice(4, 6));
    const day = Number(digits.slice(6, 8));
    if (year < 1900 || year > 2100 || month < 1 || month > 12 || day < 1 || day > 31) return null;
    const dt = new Date(Date.UTC(year, month - 1, day));
    if (dt.getUTCFullYear() !== year || dt.getUTCMonth() !== month - 1 || dt.getUTCDate() !== day) return null;
    return { year, month, day };
  }

  function buildAnswersPayload(contactChannel, feeManWon) {
    const feeWon = Math.max(20000, Math.min(1000000, feeManWon * 10000));
    if (side() === "tutor") {
      return {
        side: "tutor",
        min_floor_won: feeWon,
        tutor_archetype: "type_b_academic",
        supported_tracks: [
          "business_conversation",
          "presentation",
          "toeic_speaking",
          "opic",
          "fluency_first",
          "balanced",
        ],
        supported_age_bands: ["adult_exec", "high"],
        slot_mask: DEFAULT_SLOT_MASK,
        modality: "online",
        district_band: "gangnam_seocho",
        open_edu_affiliated: false,
        contact_channel: contactChannel,
      };
    }
    return {
      side: "seeker",
      max_budget_won: feeWon,
      learner_profile: {
        anxiety_band: "low",
        wtc_band: "moderate",
        dimensions: {
          logical: 3,
          creative: 3,
          inquiry: 3,
          resilience: 3,
          expression: 3,
        },
        archetype: "confident_learner",
      },
      goal_track: "business_conversation",
      slot_mask: DEFAULT_SLOT_MASK,
      modality: "online",
      district_band: "gangnam_seocho",
      age_band: "adult_exec",
      contact_channel: contactChannel,
    };
  }

  async function submitIdentity(form) {
    const errorBox = one("[data-auth-error]", form);
    if (errorBox) errorBox.hidden = true;
    let ok = true;

    const name = form.elements.name.value.trim();
    setError(form, "name", name ? "" : "이름을 입력해 주세요.");
    if (!name) ok = false;

    const birthRaw = form.elements.birth_date.value.trim();
    const birthDate = parseBirthDate(birthRaw);
    setError(
      form,
      "birth_date",
      !birthRaw ? "생년월일을 입력해 주세요." : !birthDate ? "생년월일 8자리를 정확히 입력해 주세요." : ""
    );
    if (!birthDate) ok = false;

    const phoneDigits = form.elements.phone.value.replace(/[^0-9]/g, "");
    const phoneOk = /^01[0-9]{8,9}$/.test(phoneDigits);
    setError(
      form,
      "phone",
      !phoneDigits ? "휴대폰 번호를 입력해 주세요." : !phoneOk ? "휴대폰 번호 형식을 확인해 주세요." : ""
    );
    if (!phoneOk) ok = false;

    const carrier = one('input[name="carrier"]:checked', form);
    setError(form, "carrier", carrier ? "" : "통신사를 선택해 주세요.");
    if (!carrier) ok = false;

    const method = one('input[name="method"]:checked', form);
    setError(form, "method", method ? "" : "간편인증 수단을 선택해 주세요.");
    if (!method) ok = false;

    const contactChannel = form.elements.contact_channel.value.trim();
    const contactOk = contactChannel.length > 0 && contactChannel.length <= 128;
    setError(
      form,
      "contact_channel",
      contactOk ? "" : "양측 승인 후 공개할 연락 수단을 입력해 주세요."
    );
    if (!contactOk) ok = false;

    const feeRaw = form.elements.fee_man_won ? form.elements.fee_man_won.value.trim() : "";
    const defaultFee = side() === "tutor" ? 6 : 8;
    const feeManWon = feeRaw === "" ? defaultFee : Number(feeRaw);
    const feeOk = Number.isInteger(feeManWon) && feeManWon >= 2 && feeManWon <= 100;
    setError(
      form,
      "fee_man_won",
      feeOk ? "" : "시간당 금액은 2~100만 원 사이 정수로 입력해 주세요."
    );
    if (!feeOk) ok = false;

    if (!ok) {
      const first = one(".has-error input", form);
      if (first) first.focus();
      return;
    }

    const button = one('button[type="submit"]', form);
    button.disabled = true;
    try {
      const ansRes = await fetch("/v1/sessions/" + sessionId() + "/answers", {
        method: "POST",
        cache: "no-store",
        headers: { "content-type": "application/json" },
        body: JSON.stringify(buildAnswersPayload(contactChannel, feeManWon)),
      });
      if (!ansRes.ok) {
        const data = await ansRes.json().catch(() => ({}));
        if (returnWithError(data.return_url, data.reason || "provider_error")) return;
        showBox("[data-auth-error]", "[data-auth-error-text]", "입력한 연락처와 조건을 다시 확인해 주세요.");
        button.disabled = false;
        return;
      }

      const authRes = await fetch("/v1/sessions/" + sessionId() + "/auth", {
        method: "POST",
        cache: "no-store",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          identity: {
            name,
            birth_date: birthDate,
            phone: phoneDigits,
            carrier: carrier.value,
          },
          method: method.value,
        }),
      });
      if (authRes.ok) {
        window.location.assign("/s/" + sessionId() + "/approve");
        return;
      }
      const data = await authRes.json().catch(() => ({}));
      if (returnWithError(data.return_url, data.reason || "provider_error")) return;
      const msg = authRes.status === 404 && data.error === "not_found"
        ? "입력한 본인 정보를 찾을 수 없어요. 이름을 다시 확인해 주세요."
        : "간편인증을 시작하지 못했어요. 잠시 후 다시 시도해 주세요.";
      showBox("[data-auth-error]", "[data-auth-error-text]", msg);
    } catch {
      showBox("[data-auth-error]", "[data-auth-error-text]", "연결이 끊겼어요. 잠시 후 다시 시도해 주세요.");
    }
    button.disabled = false;
  }

  async function finishAndProceed() {
    const statusText = one("[data-approve-status]");
    if (statusText) statusText.textContent = "검증 결과를 확인하고 있어요...";
    try {
      const finRes = await fetch("/v1/sessions/" + sessionId() + "/finish", {
        method: "POST",
        cache: "no-store",
      });
      const finData = await finRes.json().catch(() => ({}));
      if (!finRes.ok) {
        if (finRes.status === 409 && finData.error === "already_finished") {
          await mintAndReturn(null);
          return;
        }
        if (returnWithError(finData.return_url, finData.reason || "provider_error")) return;
        showBox("[data-approve-error]", "[data-approve-error-text]", "검증 결과를 정리하지 못했어요. 다시 시도해 주세요.");
        return;
      }
      if (finData.requires_disclosure) {
        window.location.replace("/s/" + sessionId() + "/notice");
        return;
      }
      await mintAndReturn(null);
    } catch {
      showBox("[data-approve-error]", "[data-approve-error-text]", "연결이 끊겼어요. 잠시 후 다시 시도해 주세요.");
    }
  }

  async function mintAndReturn(choice) {
    const buttons = Array.from(document.querySelectorAll("[data-action]"));
    for (const btn of buttons) btn.disabled = true;
    try {
      if (choice) {
        const discRes = await fetch("/v1/sessions/" + sessionId() + "/disclosure", {
          method: "POST",
          cache: "no-store",
          headers: { "content-type": "application/json" },
          body: JSON.stringify({ choice }),
        });
        if (!discRes.ok) {
          const data = await discRes.json().catch(() => ({}));
          if (returnWithError(data.return_url, data.reason || "provider_error")) return;
          showBox("[data-notice-error]", "[data-notice-error-text]", "선택을 저장하지 못했어요. 다시 시도해 주세요.");
          for (const btn of buttons) btn.disabled = false;
          return;
        }
      }
      const tokRes = await fetch("/v1/sessions/" + sessionId() + "/token", {
        method: "POST",
        cache: "no-store",
      });
      const data = await tokRes.json().catch(() => ({}));
      if (!tokRes.ok) {
        if (returnWithError(data.return_url, data.reason || "provider_error")) return;
        const targetErr = page() === "notice" ? "[data-notice-error]" : "[data-approve-error]";
        const targetTxt = page() === "notice" ? "[data-notice-error-text]" : "[data-approve-error-text]";
        showBox(targetErr, targetTxt, "검증 토큰을 발급하지 못했어요. 다시 시도해 주세요.");
        for (const btn of buttons) btn.disabled = false;
        return;
      }
      if (data.return_url && data.party_token) {
        const savedKey = takeSavedKey();
        const frag = savedKey
          ? "#k=" + savedKey + "&pt=" + encodeURIComponent(data.party_token)
          : "#pt=" + encodeURIComponent(data.party_token);
        window.location.replace(data.return_url + frag);
        return;
      }
      const targetErr = page() === "notice" ? "[data-notice-error]" : "[data-approve-error]";
      const targetTxt = page() === "notice" ? "[data-notice-error-text]" : "[data-approve-error-text]";
      showBox(targetErr, targetTxt, "돌아갈 주소를 찾지 못했어요.");
    } catch {
      const targetErr = page() === "notice" ? "[data-notice-error]" : "[data-approve-error]";
      const targetTxt = page() === "notice" ? "[data-notice-error-text]" : "[data-approve-error-text]";
      showBox(targetErr, targetTxt, "연결이 끊겼어요. 잠시 후 다시 시도해 주세요.");
    }
    for (const btn of buttons) btn.disabled = false;
  }

  function startApprovePoll() {
    if (document.body.dataset.ready === "true") {
      mintAndReturn(null);
      return;
    }
    let stopped = false;
    let ticks = 0;
    let timer = null;
    const nextDelay = () => {
      if (document.hidden) return 2500;
      if (ticks < 20) return 150;
      if (ticks < 40) return 500;
      return 1200;
    };
    const schedule = (delay) => {
      if (stopped) return;
      window.clearTimeout(timer);
      timer = window.setTimeout(pollOnce, delay);
    };
    const pollOnce = async () => {
      if (stopped) return;
      ticks += 1;
      try {
        const res = await fetch("/v1/sessions/" + sessionId() + "/status", { cache: "no-store" });
        const data = await res.json().catch(() => ({}));
        if (data.state === "approved") {
          stopped = true;
          await finishAndProceed();
          return;
        }
        if (data.state === "failed" || !res.ok) {
          stopped = true;
          if (returnWithError(data.return_url, data.reason || "provider_error")) return;
          showBox("[data-approve-error]", "[data-approve-error-text]", "인증이 완료되지 않았어요. 방 링크에서 다시 시도해 주세요.");
          return;
        }
      } catch {
      }
      if (!stopped) schedule(nextDelay());
    };
    document.addEventListener("visibilitychange", () => {
      if (!stopped && !document.hidden) schedule(150);
    });
    pollOnce();
  }

  document.addEventListener("submit", (event) => {
    const idForm = event.target.closest('[data-form="identity"]');
    if (idForm) {
      event.preventDefault();
      submitIdentity(idForm);
    }
  });

  document.addEventListener("click", (event) => {
    const target = event.target.closest("[data-action]");
    if (!target || target.disabled) return;
    if (target.dataset.action === "choose-disclosure") {
      mintAndReturn(target.dataset.choice);
    }
  });

  document.addEventListener("input", (event) => {
    const box = event.target.closest(".has-error");
    if (box) setError(box.closest("form"), box.dataset.field, "");
  });

  function init() {
    captureHashKey();
    if (page() === "approve") startApprovePoll();
  }

  window.addEventListener("pageshow", (event) => {
    if (event.persisted) window.location.reload();
  });

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init);
  else init();
})();
