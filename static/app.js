(function () {
  "use strict";

  // 1. Zero-flash, 0-ms date switching (client-side month slot map) + prefetched month/week swap
  var bookingSwapSeq = 0;
  var bookingAbortCtrl = null;
  var swapHtmlCache = new Map();
  var SWAP_CACHE_TTL_MS = 45000;
  var parsedMonthSlots = null;

  function loadMonthSlotsMap() {
    var script = document.querySelector("[data-booking-swap] script[data-month-slots]");
    if (!script) {
      parsedMonthSlots = null;
      return;
    }
    try {
      parsedMonthSlots = JSON.parse(script.textContent || "{}");
    } catch (_) {
      parsedMonthSlots = null;
    }
  }

  function cacheSetHtml(url, html) {
    if (swapHtmlCache.size >= 16) {
      var oldest = swapHtmlCache.keys().next().value;
      if (oldest) swapHtmlCache.delete(oldest);
    }
    swapHtmlCache.set(url, { html: html, ts: Date.now() });
  }

  function cacheGetHtml(url) {
    var hit = swapHtmlCache.get(url);
    if (!hit) return null;
    if (Date.now() - hit.ts > SWAP_CACHE_TTL_MS) {
      swapHtmlCache.delete(url);
      return null;
    }
    return hit.html;
  }

  function prefetchBookingUrl(url) {
    if (!url || !window.fetch || cacheGetHtml(url)) return;
    fetch(url, { credentials: "same-origin" })
      .then(function (r) {
        return r.ok ? r.text() : null;
      })
      .then(function (html) {
        if (html) cacheSetHtml(url, html);
      })
      .catch(function () {});
  }

  function prefetchMonthNeighbors() {
    var links = document.querySelectorAll("[data-booking-swap] .month-nav a[href]");
    links.forEach(function (a) {
      prefetchBookingUrl(a.href);
    });
  }

  function applySwappedHtml(curSwap, html, targetUrl, mode, savedFields) {
    var doc = new DOMParser().parseFromString(html, "text/html");
    var nextSwap = doc.querySelector("[data-booking-swap]");
    if (!nextSwap) {
      window.location.href = targetUrl;
      return;
    }
    curSwap.innerHTML = nextSwap.innerHTML;
    loadMonthSlotsMap();

    if (window.turnstile && typeof window.turnstile.render === "function") {
      curSwap.querySelectorAll(".cf-turnstile").forEach(function (el) {
        if (!el.childElementCount) {
          try {
            window.turnstile.render(el);
          } catch (_) {}
        }
      });
    }

    ["guest_name", "guest_email", "topic"].forEach(function (id) {
      var el = document.getElementById(id);
      if (el && savedFields[id]) el.value = savedFields[id];
    });

    var nextTzCompare = doc.getElementById("tz-compare-text");
    var curTzCompare = document.getElementById("tz-compare-text");
    if (nextTzCompare && curTzCompare) {
      curTzCompare.textContent = nextTzCompare.textContent;
    }

    var nextTzSelect = doc.getElementById("guest-tz-select");
    var curTzSelect = document.getElementById("guest-tz-select");
    if (nextTzSelect && curTzSelect && curTzSelect.value !== nextTzSelect.value) {
      curTzSelect.value = nextTzSelect.value;
    }

    if (mode === "push" && window.history && window.history.pushState) {
      window.history.pushState({ bookingSwap: true }, "", targetUrl);
    } else if (mode === "replace" && window.history && window.history.replaceState) {
      window.history.replaceState({ bookingSwap: true }, "", targetUrl);
    }

    setTimeout(prefetchMonthNeighbors, 40);
  }

  function switchDateInstantly(navLink) {
    var dateIso = navLink.getAttribute("data-date-iso");
    if (!dateIso || !parsedMonthSlots || !parsedMonthSlots[dateIso]) return false;
    var entry = parsedMonthSlots[dateIso];
    var slotsContainer = document.querySelector("[data-booking-swap] [data-slots-container]");
    var slotInput = document.getElementById("selected-slot-input");
    if (!entry || !entry.slots || !entry.slots.length || !slotsContainer || !slotInput) {
      return false;
    }

    // 1. Highlight selected day immediately
    document
      .querySelectorAll("[data-booking-swap] a.cal-day.selected, [data-booking-swap] a.week-day.selected")
      .forEach(function (el) {
        el.classList.remove("selected");
        if (el.classList.contains("week-day")) el.classList.add("avail");
      });
    navLink.classList.add("selected");

    // 2. Update date headings, slot count, and duration summary
    document.querySelectorAll("[data-booking-swap] [data-selected-date-label]").forEach(function (el) {
      el.textContent = entry.date_label;
    });
    document.querySelectorAll("[data-booking-swap] [data-slots-count]").forEach(function (el) {
      el.textContent = entry.slots.length + " slots";
    });
    document.querySelectorAll("[data-booking-swap] [data-date-summary]").forEach(function (el) {
      var dur = el.getAttribute("data-duration") || "";
      el.textContent = entry.date_label + (dur ? " · " + dur + " min" : "");
    });

    // 3. Re-render slot buttons synchronously
    var frag = document.createDocumentFragment();
    entry.slots.forEach(function (s, idx) {
      var btn = document.createElement("button");
      btn.type = "button";
      btn.className = "slot-pill" + (s.ov ? " override" : "") + (idx === 0 ? " selected" : "");
      btn.setAttribute("data-slot-rfc", s.rfc);
      btn.setAttribute("data-guest-time", s.g);
      btn.setAttribute("data-host-time", s.h);
      btn.textContent = s.g + (s.ov ? " · Evening" : "");
      frag.appendChild(btn);
    });
    slotsContainer.innerHTML = "";
    slotsContainer.appendChild(frag);

    // 4. Sync hidden selected slot input & timezone comparison text
    var first = entry.slots[0];
    slotInput.value = first.rfc;
    var tzCompare = document.getElementById("tz-compare-text");
    if (tzCompare) {
      var hostName = tzCompare.getAttribute("data-host") || "host";
      tzCompare.textContent = first.g + " your time = " + first.h + " " + hostName + "'s time";
    }

    if (window.history && window.history.pushState) {
      window.history.pushState({ bookingSwap: true }, "", navLink.href);
    }
    return true;
  }

  function navigateBookingInPlace(targetUrl, mode) {
    var curSwap = document.querySelector("[data-booking-swap]");
    if (!curSwap || !window.fetch || !window.DOMParser) {
      if (mode === "replace") {
        window.location.replace(targetUrl);
      } else {
        window.location.href = targetUrl;
      }
      return;
    }

    var savedFields = {};
    ["guest_name", "guest_email", "topic"].forEach(function (id) {
      var el = document.getElementById(id);
      if (el && el.value) savedFields[id] = el.value;
    });

    var cachedHtml = cacheGetHtml(targetUrl);
    if (cachedHtml) {
      bookingSwapSeq++;
      applySwappedHtml(curSwap, cachedHtml, targetUrl, mode, savedFields);
      return;
    }

    if (bookingAbortCtrl) {
      try {
        bookingAbortCtrl.abort();
      } catch (_) {}
    }
    bookingAbortCtrl = typeof AbortController !== "undefined" ? new AbortController() : null;
    var mySeq = ++bookingSwapSeq;

    fetch(targetUrl, {
      credentials: "same-origin",
      signal: bookingAbortCtrl ? bookingAbortCtrl.signal : undefined,
    })
      .then(function (resp) {
        if (!resp.ok) throw new Error("HTTP " + resp.status);
        return resp.text();
      })
      .then(function (html) {
        if (mySeq !== bookingSwapSeq) return;
        cacheSetHtml(targetUrl, html);
        applySwappedHtml(curSwap, html, targetUrl, mode, savedFields);
      })
      .catch(function (err) {
        if (err && err.name === "AbortError") return;
        if (mode === "replace") {
          window.location.replace(targetUrl);
        } else {
          window.location.href = targetUrl;
        }
      });
  }

  if (document.querySelector("[data-booking-swap]")) {
    loadMonthSlotsMap();
    setTimeout(prefetchMonthNeighbors, 60);
  }

  document.addEventListener(
    "pointerenter",
    function (e) {
      var navLink = e.target && e.target.closest
        ? e.target.closest("[data-booking-swap] .month-nav a[href]")
        : null;
      if (navLink) prefetchBookingUrl(navLink.href);
    },
    true
  );

  // Auto-detect guest timezone on first visit when ?tz= is not specified (in-place, no flash)
  var tzSelect = document.getElementById("guest-tz-select");
  if (tzSelect) {
    var params = new URLSearchParams(window.location.search);
    if (!params.has("tz")) {
      try {
        var detected = Intl.DateTimeFormat().resolvedOptions().timeZone;
        if (detected) {
          var hasOpt = Array.from(tzSelect.options).some(function (o) {
            return o.value === detected;
          });
          if (!hasOpt) {
            var opt = document.createElement("option");
            opt.value = detected;
            opt.textContent = detected;
            tzSelect.appendChild(opt);
          }
          var changed = tzSelect.value !== detected;
          tzSelect.value = detected;
          params.set("tz", detected);
          var nextTzUrl = window.location.pathname + "?" + params.toString();
          if (changed) {
            navigateBookingInPlace(nextTzUrl, "replace");
          } else if (window.history && window.history.replaceState) {
            window.history.replaceState({ bookingSwap: true }, "", nextTzUrl);
          }
        }
      } catch (_) {}
    }
  }

  // Delegated timezone change handler (works across all 3 themes even after DOM swaps)
  document.addEventListener("change", function (e) {
    var sel = e.target;
    if (!sel || sel.id !== "guest-tz-select") return;
    var next = new URLSearchParams(window.location.search);
    next.set("tz", sel.value);
    navigateBookingInPlace(window.location.pathname + "?" + next.toString(), "push");
  });

  // Delegated date / week / month link click handler + slot pill selector (zero page reload)
  document.addEventListener("click", function (e) {
    var slotBtn = e.target.closest ? e.target.closest("[data-slot-rfc]") : null;
    if (slotBtn) {
      document.querySelectorAll("[data-slot-rfc]").forEach(function (b) {
        b.classList.remove("selected");
      });
      slotBtn.classList.add("selected");
      var slotInput = document.getElementById("selected-slot-input");
      if (slotInput) {
        slotInput.value = slotBtn.getAttribute("data-slot-rfc") || "";
      }
      var tzCompare = document.getElementById("tz-compare-text");
      if (tzCompare) {
        var hostName = tzCompare.getAttribute("data-host") || "host";
        var g = slotBtn.getAttribute("data-guest-time") || "";
        var h = slotBtn.getAttribute("data-host-time") || "";
        tzCompare.textContent = g + " your time = " + h + " " + hostName + "'s time";
      }
      return;
    }

    if (e.defaultPrevented || e.button !== 0 || e.metaKey || e.ctrlKey || e.shiftKey || e.altKey) {
      return;
    }
    var navLink = e.target.closest
      ? e.target.closest(
          "[data-booking-swap] a.cal-day[href], [data-booking-swap] a.week-day[href], [data-booking-swap] .month-nav a[href]"
        )
      : null;
    if (navLink) {
      e.preventDefault();
      if (navLink.hasAttribute("data-date-iso") && switchDateInstantly(navLink)) {
        return;
      }
      navigateBookingInPlace(navLink.href, "push");
    }
  });

  window.addEventListener("popstate", function () {
    if (document.querySelector("[data-booking-swap]")) {
      navigateBookingInPlace(window.location.href, "pop");
    }
  });

  // 3. One-click copy buttons + auto-copy for freshly created personal invite links
  document.querySelectorAll("[data-copy]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var text = btn.getAttribute("data-copy") || "";
      if (!text) return;
      var orig = btn.textContent;
      var done = function () {
        btn.textContent = "Copied";
        setTimeout(function () {
          btn.textContent = orig;
        }, 1500);
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(done).catch(done);
      } else {
        done();
      }
    });
  });

  var autoCopyBanner = document.querySelector("[data-auto-copy]");
  if (autoCopyBanner && navigator.clipboard && navigator.clipboard.writeText) {
    var autoUrl = autoCopyBanner.getAttribute("data-auto-copy") || "";
    if (autoUrl) {
      navigator.clipboard.writeText(autoUrl).catch(function () {});
    }
  }

  var openOauthBtn = document.getElementById("open-oauth-creds-btn");
  var oauthDetails = document.getElementById("oauth-creds-details");
  if (openOauthBtn && oauthDetails) {
    openOauthBtn.addEventListener("click", function () {
      oauthDetails.open = true;
      oauthDetails.scrollIntoView({ behavior: "smooth", block: "nearest" });
    });
  }

  // 4. MCP config snippet tabs
  var codeTabs = document.querySelectorAll("[data-mcp-tab]");
  var copySnippetBtn = document.getElementById("copy-mcp-snippet-btn");
  codeTabs.forEach(function (tab) {
    tab.addEventListener("click", function () {
      var targetId = tab.getAttribute("data-mcp-tab");
      codeTabs.forEach(function (t) {
        t.classList.remove("active");
      });
      tab.classList.add("active");
      document.querySelectorAll("[data-mcp-panel]").forEach(function (panel) {
        var active = panel.getAttribute("data-mcp-panel") === targetId;
        panel.style.display = active ? "block" : "none";
        if (active && copySnippetBtn) {
          copySnippetBtn.setAttribute("data-copy", panel.textContent || "");
        }
      });
    });
  });

  // 5. Meeting Type duration quick-select pills & topic color swatches
  document.querySelectorAll("[data-duration-pill]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var val = btn.getAttribute("data-duration-pill");
      var form = btn.closest("form");
      if (!form || !val) return;
      var input = form.querySelector('input[name="duration_minutes"]');
      if (input) input.value = val;
      form.querySelectorAll("[data-duration-pill]").forEach(function (p) {
        p.classList.toggle("active", p === btn);
      });
    });
  });

  document.querySelectorAll("[data-topic-swatch]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var hex = btn.getAttribute("data-topic-swatch");
      var form = btn.closest("form");
      if (!form || !hex) return;
      var input = form.querySelector('input[name="topic_color"]');
      if (input) input.value = hex;
      form.querySelectorAll("[data-topic-swatch]").forEach(function (p) {
        p.classList.toggle("active", p === btn);
      });
    });
  });

  // 5b. Public Directory (/): attach detected guest timezone to topic cards for zero-delay drill-down
  var topicCards = document.querySelectorAll("[data-topic-card]");
  if (topicCards.length > 0) {
    try {
      var dirParams = new URLSearchParams(window.location.search);
      var detectedTz =
        dirParams.get("tz") || Intl.DateTimeFormat().resolvedOptions().timeZone;
      if (detectedTz) {
        topicCards.forEach(function (card) {
          var rawHref = card.getAttribute("href") || "";
          if (!rawHref || rawHref.indexOf("tz=") !== -1) return;
          var sep = rawHref.indexOf("?") === -1 ? "?" : "&";
          card.setAttribute("href", rawHref + sep + "tz=" + encodeURIComponent(detectedTz));
        });
      }
    } catch (_) {}
  }

  // 5c. Shared image compression helpers (up to 5 MB -> crisp 256x256 WebP/JPEG)
  function formatBytesLabel(bytes) {
    if (bytes >= 1048576) {
      return (bytes / 1048576).toFixed(2) + " MB";
    }
    return Math.max(0.1, bytes / 1024).toFixed(1) + " KB";
  }

  function estimateDataUriBytes(uri) {
    var comma = uri.indexOf(",");
    if (comma < 0) return 0;
    return Math.max(100, Math.round((uri.length - comma - 1) * 0.75));
  }

  function compressAvatarImage(file, onDone, onErr) {
    var isSvg = file.type === "image/svg+xml" || /\.svg$/i.test(file.name || "");
    if (isSvg && file.size <= 131072) {
      var reader = new FileReader();
      reader.onload = function () {
        var uri = String(reader.result || "");
        onDone({ uri: uri, outBytes: file.size, dim: 0 });
      };
      reader.onerror = function () {
        onErr("Could not read SVG file.");
      };
      reader.readAsDataURL(file);
      return;
    }

    var objectUrl = URL.createObjectURL(file);
    var img = new Image();
    img.onload = function () {
      try {
        var w = img.naturalWidth || img.width || 0;
        var h = img.naturalHeight || img.height || 0;
        var srcSide = Math.min(w, h);
        if (srcSide <= 0) {
          URL.revokeObjectURL(objectUrl);
          onErr("Could not decode image file. Please try another PNG, JPG, or WebP.");
          return;
        }
        var sx = Math.floor((w - srcSide) / 2);
        var sy = Math.floor((h - srcSide) / 2);
        var targetSide = Math.min(256, srcSide);

        var curCanvas = document.createElement("canvas");
        var curSide = srcSide > targetSide * 2 ? Math.max(targetSide, Math.floor(srcSide / 2)) : targetSide;
        curCanvas.width = curSide;
        curCanvas.height = curSide;
        var curCtx = curCanvas.getContext("2d");
        curCtx.imageSmoothingEnabled = true;
        curCtx.imageSmoothingQuality = "high";
        curCtx.drawImage(img, sx, sy, srcSide, srcSide, 0, 0, curSide, curSide);

        while (curSide > targetSide) {
          var nextSide = curSide > targetSide * 2 ? Math.floor(curSide / 2) : targetSide;
          var nextCanvas = document.createElement("canvas");
          nextCanvas.width = nextSide;
          nextCanvas.height = nextSide;
          var nextCtx = nextCanvas.getContext("2d");
          nextCtx.imageSmoothingEnabled = true;
          nextCtx.imageSmoothingQuality = "high";
          nextCtx.drawImage(curCanvas, 0, 0, curSide, curSide, 0, 0, nextSide, nextSide);
          curCanvas = nextCanvas;
          curCtx = nextCtx;
          curSide = nextSide;
        }

        URL.revokeObjectURL(objectUrl);

        var uri = curCanvas.toDataURL("image/webp", 0.86);
        var encodedFormat = "webp";
        if (uri.indexOf("data:image/webp;base64,") !== 0) {
          var isOpaque = true;
          try {
            var pixels = curCtx.getImageData(0, 0, targetSide, targetSide).data;
            for (var i = 3; i < pixels.length; i += 4) {
              if (pixels[i] < 255) {
                isOpaque = false;
                break;
              }
            }
          } catch (_) {
            isOpaque = /jpe?g/i.test(file.type || file.name || "");
          }
          if (isOpaque) {
            uri = curCanvas.toDataURL("image/jpeg", 0.86);
            encodedFormat = "jpeg";
          } else {
            uri = curCanvas.toDataURL("image/png");
            encodedFormat = "png";
          }
        }

        if (uri.length > 110000 && (encodedFormat === "webp" || encodedFormat === "jpeg")) {
          uri = curCanvas.toDataURL("image/" + encodedFormat, 0.72);
        }

        onDone({
          uri: uri,
          outBytes: estimateDataUriBytes(uri),
          dim: targetSide,
        });
      } catch (_) {
        URL.revokeObjectURL(objectUrl);
        onErr("Failed to optimize image. Please try a PNG, JPG, or WebP file.");
      }
    };
    img.onerror = function () {
      URL.revokeObjectURL(objectUrl);
      onErr("Could not decode image file. Please choose a valid PNG, JPG, WebP, or SVG.");
    };
    img.src = objectUrl;
  }

  // 6. Option C Pipeline Stage Drawers, Sync Subtabs & Segmented Schedule Workspace
  var activeStageKey = "";
  function setOpenStage(stageKey) {
    activeStageKey = stageKey || "";
    var drawerTarget =
      stageKey === "sync-google" || stageKey === "sync-ics" ? "sync" : stageKey;

    document.querySelectorAll("[data-stage-drawer]").forEach(function (drawer) {
      var show = drawer.getAttribute("data-stage-drawer") === drawerTarget;
      drawer.style.display = show ? "block" : "none";
    });
    document.querySelectorAll("[data-stage-card]").forEach(function (card) {
      card.classList.toggle(
        "is-editing",
        card.getAttribute("data-stage-card") === drawerTarget
      );
    });

    if (stageKey === "sync-google" || stageKey === "sync-ics") {
      var sub = stageKey === "sync-ics" ? "ics" : "google";
      document.querySelectorAll("[data-sync-subtab]").forEach(function (t) {
        t.classList.toggle("active", t.getAttribute("data-sync-subtab") === sub);
      });
      document.querySelectorAll("[data-sync-panel]").forEach(function (p) {
        p.style.display = p.getAttribute("data-sync-panel") === sub ? "block" : "none";
      });
    }
  }

  document.querySelectorAll("[data-open-stage]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var target = btn.getAttribute("data-open-stage") || "";
      if (activeStageKey === target) {
        setOpenStage("");
      } else {
        setOpenStage(target);
      }
    });
  });

  document.querySelectorAll("[data-close-stage]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      setOpenStage("");
    });
  });

  document.querySelectorAll("[data-sync-subtab]").forEach(function (tab) {
    tab.addEventListener("click", function () {
      var sub = tab.getAttribute("data-sync-subtab") || "google";
      setOpenStage(sub === "ics" ? "sync-ics" : "sync-google");
    });
  });

  // Segmented tabs: Working Hours vs Date Overrides
  var saveHoursBtn = document.getElementById("save-hours-btn");
  document.querySelectorAll("[data-sched-tab]").forEach(function (tab) {
    tab.addEventListener("click", function () {
      var target = tab.getAttribute("data-sched-tab") || "hours";
      document.querySelectorAll("[data-sched-tab]").forEach(function (t) {
        t.classList.toggle("active", t === tab);
      });
      document.querySelectorAll("[data-sched-panel]").forEach(function (p) {
        p.style.display =
          p.getAttribute("data-sched-panel") === target ? "block" : "none";
      });
      if (saveHoursBtn) {
        saveHoursBtn.style.display = target === "hours" ? "" : "none";
      }
    });
  });

  // Live toggle for Mon-Sun rows (Available time inputs <-> Unavailable)
  document.querySelectorAll('[data-day-row] input[type="checkbox"]').forEach(function (cb) {
    cb.addEventListener("change", function () {
      var row = cb.closest("[data-day-row]");
      if (row) row.classList.toggle("is-off", !cb.checked);
    });
  });

  // All-day toggle in Date Overrides form
  var ovAllDay = document.getElementById("ov_all_day");
  var ovTimeRow = document.getElementById("ov_time_row");
  if (ovAllDay && ovTimeRow) {
    ovAllDay.addEventListener("change", function () {
      ovTimeRow.style.display = ovAllDay.checked ? "none" : "grid";
    });
  }

  // 7. Admin Appearance v3: Public Home Page (/) + Live Guest Preview + Secondary Color & Wallpaper
  var pvRoot = document.getElementById("appearance-preview-root");
  if (pvRoot) {
    var hostNameInput = document.getElementById("host-name-input");
    var hostHeadlineInput = document.getElementById("host-headline-input");
    var welcomeMsgInput = document.getElementById("welcome-message-input");
    var avatarFileInput = document.getElementById("avatar-file-input");
    var avatarDataUriInput = document.getElementById("avatar-data-uri-input");
    var avatarFilenameInput = document.getElementById("avatar-filename-input");
    var clearAvatarInput = document.getElementById("clear-avatar-input");
    var avatarThumbImg = document.getElementById("avatar-thumb-img");
    var avatarThumbInitial = document.getElementById("avatar-thumb-initial");
    var avatarFileStatus = document.getElementById("avatar-file-status");
    var avatarRemoveBtn = document.getElementById("avatar-remove-btn");
    var avatarUploadErr = document.getElementById("avatar-upload-error");
    var accentPicker = document.getElementById("accent-color-picker");
    var accentHex = document.getElementById("accent-hex-input");
    var secPicker = document.getElementById("secondary-color-picker");
    var secHex = document.getElementById("secondary-hex-input");
    var secAutoBtn = document.getElementById("secondary-auto-btn");
    var secAutoInput = document.getElementById("secondary-auto-input");
    var bgPatternSelect = document.getElementById("bg-pattern-select");
    var bgOpacityRange = document.getElementById("bg-opacity-range");
    var bgOpacityLabel = document.getElementById("bg-opacity-label");
    var bgFileInput = document.getElementById("bg-file-input");
    var bgDataUriInput = document.getElementById("bg-data-uri-input");
    var bgFilenameInput = document.getElementById("bg-filename-input");
    var clearBgInput = document.getElementById("clear-bg-input");
    var bgRemoveBtn = document.getElementById("bg-remove-btn");
    var bgFileStatus = document.getElementById("bg-file-status");
    var bgUploadErr = document.getElementById("bg-upload-error");
    var brandInput = document.getElementById("brand-name-input");
    var monoCb = document.getElementById("monogram-fallback-cb");
    var hidePowCb = document.getElementById("hide-powered-cb");
    var logoFileInput = document.getElementById("logo-file-input");
    var logoDataUriInput = document.getElementById("logo-data-uri-input");
    var logoFilenameInput = document.getElementById("logo-filename-input");
    var clearLogoInput = document.getElementById("clear-logo-input");
    var logoThumbImg = document.getElementById("logo-thumb-img");
    var logoThumbMono = document.getElementById("logo-thumb-mono");
    var logoFileStatus = document.getElementById("logo-file-status");
    var logoRemoveBtn = document.getElementById("logo-remove-btn");
    var logoUploadErr = document.getElementById("logo-upload-error");
    var monoPreviewCode = document.getElementById("monogram-preview-code");
    var pvThemeBadge = document.getElementById("preview-theme-badge");
    var pvChromeUrl = document.getElementById("preview-chrome-url");
    var pvOpenLink = document.getElementById("preview-open-link");
    var currentPreviewPage = pvRoot.getAttribute("data-initial-page") || "directory";
    var unsavedBar = document.getElementById("appearance-unsaved-bar");
    var discardBtn = document.getElementById("appearance-discard-btn");
    var saveAppearanceBtn = unsavedBar
      ? unsavedBar.querySelector(".unsaved-save-btn")
      : null;
    var previewSaveBadge = document.getElementById("preview-save-badge");
    var previewStatusDot = document.getElementById("preview-status-dot");
    var appearanceForm = document.getElementById("appearance-form");
    var resetForm = document.getElementById("reset-appearance-form");
    var pendingImageOps = 0;

    function adjustPendingImageOps(delta) {
      pendingImageOps = Math.max(0, pendingImageOps + delta);
      if (saveAppearanceBtn) {
        saveAppearanceBtn.disabled = pendingImageOps > 0;
        saveAppearanceBtn.textContent =
          pendingImageOps > 0 ? "Optimizing..." : "Save Appearance";
      }
    }

    var currentAvatarUri =
      pvRoot.getAttribute("data-has-avatar") === "1"
        ? pvRoot.getAttribute("data-avatar-uri") || ""
        : "";
    var currentLogoUri =
      pvRoot.getAttribute("data-has-logo") === "1"
        ? pvRoot.getAttribute("data-logo-uri") || ""
        : "";
    var currentBgUri =
      pvRoot.getAttribute("data-has-bg-image") === "1"
        ? pvRoot.getAttribute("data-bg-image-uri") || ""
        : "";
    var hostFallback = pvRoot.getAttribute("data-host-name") || "Alex Carter";
    var isSecondaryAuto =
      !secAutoInput || secAutoInput.value !== "0";
    var isSubmitting = false;

    var initialState = {
      rootMode: pvRoot.getAttribute("data-initial-root-mode") || "directory",
      hostName: hostNameInput ? hostNameInput.value : hostFallback,
      hostHeadline: hostHeadlineInput ? hostHeadlineInput.value : "",
      welcomeMessage: welcomeMsgInput ? welcomeMsgInput.value : "",
      avatarUri: currentAvatarUri,
      avatarFilename: avatarFilenameInput ? avatarFilenameInput.value : "",
      theme: pvRoot.getAttribute("data-initial-theme") || "editorial",
      tone: pvRoot.getAttribute("data-initial-tone") || "warm",
      corners: pvRoot.getAttribute("data-initial-corners") || "rounded",
      accentHex: (pvRoot.getAttribute("data-initial-accent") || "#903F00").toUpperCase(),
      secondaryHex: (pvRoot.getAttribute("data-initial-secondary") || "#FFF1EB").toUpperCase(),
      secondaryAuto: pvRoot.getAttribute("data-initial-secondary-auto") !== "0",
      bgPattern: pvRoot.getAttribute("data-initial-bg-pattern") || "none",
      bgOpacity: String(pvRoot.getAttribute("data-initial-bg-opacity") || "15"),
      brandName: brandInput ? brandInput.value : "",
      monogram: monoCb ? monoCb.checked : true,
      hidePowered: hidePowCb ? hidePowCb.checked : false,
      logoUri: currentLogoUri,
      logoFilename: logoFilenameInput ? logoFilenameInput.value : "",
      bgUri: currentBgUri,
      bgFilename: bgFilenameInput ? bgFilenameInput.value : "",
    };

    function isAppearanceDirty() {
      var rootMode = getCheckedVal("root_mode", "directory");
      var hName = hostNameInput ? hostNameInput.value : initialState.hostName;
      var hHead = hostHeadlineInput ? hostHeadlineInput.value : "";
      var hWelcome = welcomeMsgInput ? welcomeMsgInput.value : "";
      var theme = getCheckedVal("layout_theme", "editorial");
      var tone = getCheckedVal("surface_tone", "warm");
      var corners = getCheckedVal("corner_style", "rounded");
      var accent = (accentHex ? accentHex.value.trim() : "#903F00").toUpperCase();
      var sec = (secHex ? secHex.value.trim() : "#FFF1EB").toUpperCase();
      var pat = bgPatternSelect ? bgPatternSelect.value : "none";
      var op = bgOpacityRange ? String(bgOpacityRange.value) : "15";
      var bName = brandInput ? brandInput.value : "";
      var mono = monoCb ? monoCb.checked : true;
      var hide = hidePowCb ? hidePowCb.checked : false;

      if (rootMode !== initialState.rootMode) return true;
      if (hName !== initialState.hostName) return true;
      if (hHead !== initialState.hostHeadline) return true;
      if (hWelcome !== initialState.welcomeMessage) return true;
      if (currentAvatarUri !== initialState.avatarUri) return true;
      if (theme !== initialState.theme) return true;
      if (tone !== initialState.tone) return true;
      if (corners !== initialState.corners) return true;
      if (accent !== initialState.accentHex) return true;
      if (isSecondaryAuto !== initialState.secondaryAuto) return true;
      if (!isSecondaryAuto && sec !== initialState.secondaryHex) return true;
      if (pat !== initialState.bgPattern) return true;
      if (op !== initialState.bgOpacity) return true;
      if (bName !== initialState.brandName) return true;
      if (mono !== initialState.monogram) return true;
      if (hide !== initialState.hidePowered) return true;
      if (currentLogoUri !== initialState.logoUri) return true;
      if (currentBgUri !== initialState.bgUri) return true;
      return false;
    }

    function updateDirtyUi() {
      var dirty = isAppearanceDirty();
      if (unsavedBar) {
        unsavedBar.classList.toggle("is-visible", dirty);
        unsavedBar.setAttribute("aria-hidden", dirty ? "false" : "true");
      }
      document.body.classList.toggle("has-unsaved-dock", dirty);
      if (previewSaveBadge) {
        previewSaveBadge.textContent = dirty ? "Unsaved preview" : "Saved & Live";
        previewSaveBadge.classList.toggle("badge-warning", dirty);
        previewSaveBadge.classList.toggle("badge-success", !dirty);
      }
      if (previewStatusDot) {
        previewStatusDot.className = dirty ? "dot-amber" : "dot-green";
      }
    }

    function setRadioVal(name, val) {
      document.querySelectorAll('input[name="' + name + '"]').forEach(function (r) {
        r.checked = r.value === val;
      });
    }

    var TONES = {
      warm: {
        bg: "#FDFBF7",
        card: "#FFFFFF",
        surface: "#FFF1EB",
        ink: "#231914",
        muted: "#564338",
        border: "#DDC1B3",
      },
      crisp: {
        bg: "#FFFFFF",
        card: "#FFFFFF",
        surface: "#F1F5F9",
        ink: "#0F172A",
        muted: "#475569",
        border: "#E2E8F0",
      },
      slate: {
        bg: "#F8FAFC",
        card: "#FFFFFF",
        surface: "#F1F5F9",
        ink: "#0F172A",
        muted: "#475569",
        border: "#CBD5E1",
      },
      carbon: {
        bg: "#0F1115",
        card: "#181B20",
        surface: "#22262E",
        ink: "#F4F4F5",
        muted: "#A1A1AA",
        border: "#2E333D",
      },
    };

    var CORNERS = {
      sharp: { radius: "4px", btn: "3px", slot: "3px" },
      rounded: { radius: "10px", btn: "7px", slot: "8px" },
      pill: { radius: "16px", btn: "9999px", slot: "9999px" },
    };

    var THEME_LABELS = {
      editorial: "Editorial Split",
      centered: "Minimal Centered",
      sidebar: "Studio Sidebar",
    };

    function computeMonogram(name) {
      var clean = (name || "").trim();
      if (!clean || clean.toLowerCase() === "rustcal") return "RC";
      var words = clean.split(/\s+/).filter(Boolean);
      if (words.length >= 2) {
        return ((words[0][0] || "") + (words[1][0] || "")).toUpperCase();
      }
      var alnum = clean.replace(/[^a-zA-Z0-9]/g, "");
      if (alnum.length > 0) return alnum.slice(0, 2).toUpperCase();
      return (hostFallback[0] || "R").toUpperCase();
    }

    function hexToRgb(hex) {
      var h = (hex || "").replace("#", "").trim();
      if (!/^[0-9a-fA-F]{6}$/.test(h)) return { r: 144, g: 63, b: 0 };
      return {
        r: parseInt(h.slice(0, 2), 16),
        g: parseInt(h.slice(2, 4), 16),
        b: parseInt(h.slice(4, 6), 16),
      };
    }

    function toHex2(n) {
      return Math.max(0, Math.min(255, Math.round(n)))
        .toString(16)
        .padStart(2, "0")
        .toUpperCase();
    }

    function rgbToHex(c) {
      return "#" + toHex2(c.r) + toHex2(c.g) + toHex2(c.b);
    }

    function mixRgb(a, b, wA) {
      var wB = 1 - wA;
      return {
        r: Math.round(a.r * wA + b.r * wB),
        g: Math.round(a.g * wA + b.g * wB),
        b: Math.round(a.b * wA + b.b * wB),
      };
    }

    function getCheckedVal(name, fallback) {
      var el = document.querySelector('input[name="' + name + '"]:checked');
      return el ? el.value : fallback;
    }

    function applyPreviewBackground(toneKey, tone, primaryRgb, secRgb) {
      var pattern = bgPatternSelect ? bgPatternSelect.value : "none";
      var opPct = bgOpacityRange ? parseInt(bgOpacityRange.value, 10) || 0 : 15;
      if (bgOpacityLabel) bgOpacityLabel.textContent = opPct + "%";
      var alpha = Math.max(0, Math.min(40, opPct)) / 100;
      var pLuma = (299 * primaryRgb.r + 587 * primaryRgb.g + 114 * primaryRgb.b) / 1000;
      var patRgb =
        toneKey === "carbon" && pLuma < 70
          ? { r: 196, g: 204, b: 230 }
          : primaryRgb;
      var bgRgb = hexToRgb(tone.bg);

      var bgImage = "none";
      var bgSize = "auto";
      var bgPos = "0 0";
      if (pattern === "dots") {
        bgImage =
          "radial-gradient(rgba(" +
          patRgb.r +
          "," +
          patRgb.g +
          "," +
          patRgb.b +
          "," +
          alpha.toFixed(3) +
          ") 1.15px, transparent 1.15px)";
        bgSize = "14px 14px";
      } else if (pattern === "grid") {
        var line =
          "rgba(" +
          patRgb.r +
          "," +
          patRgb.g +
          "," +
          patRgb.b +
          "," +
          alpha.toFixed(3) +
          ")";
        bgImage =
          "linear-gradient(to right, " +
          line +
          " 1px, transparent 1px), linear-gradient(to bottom, " +
          line +
          " 1px, transparent 1px)";
        bgSize = "22px 22px";
      } else if (pattern === "topo") {
        var ring =
          "rgba(" +
          patRgb.r +
          "," +
          patRgb.g +
          "," +
          patRgb.b +
          "," +
          alpha.toFixed(3) +
          ")";
        bgImage =
          "repeating-radial-gradient(circle at 18% 22%, transparent 0, transparent 22px, " +
          ring +
          " 23px, transparent 24px)";
      } else if (pattern === "mesh") {
        var m1 =
          "rgba(" +
          patRgb.r +
          "," +
          patRgb.g +
          "," +
          patRgb.b +
          "," +
          alpha.toFixed(3) +
          ")";
        var m2 =
          "rgba(" +
          secRgb.r +
          "," +
          secRgb.g +
          "," +
          secRgb.b +
          "," +
          Math.min(0.65, alpha * 1.8).toFixed(3) +
          ")";
        bgImage =
          "radial-gradient(at 15% 15%, " +
          m1 +
          " 0px, transparent 58%), radial-gradient(at 85% 85%, " +
          m2 +
          " 0px, transparent 60%)";
      } else if (pattern === "custom" && currentBgUri) {
        var veil = (1 - alpha).toFixed(3);
        var veilColor =
          "rgba(" + bgRgb.r + "," + bgRgb.g + "," + bgRgb.b + "," + veil + ")";
        bgImage =
          "linear-gradient(" +
          veilColor +
          "," +
          veilColor +
          '), url("' +
          currentBgUri +
          '")';
        bgSize = "cover";
        bgPos = "center";
      }

      pvRoot.querySelectorAll(".pv-bg-target").forEach(function (el) {
        el.style.backgroundColor = tone.bg;
        el.style.backgroundImage = bgImage;
        el.style.backgroundSize = bgSize;
        el.style.backgroundPosition = bgPos;
      });
    }

    function syncPreview() {
      var theme = getCheckedVal("layout_theme", "editorial");
      var toneKey = getCheckedVal("surface_tone", "warm");
      var cornerKey = getCheckedVal("corner_style", "rounded");
      var rawHex = accentHex ? accentHex.value.trim() : "#903F00";
      var cleanHex = /^#[0-9a-fA-F]{6}$/.test(rawHex)
        ? rawHex.toUpperCase()
        : "#903F00";
      var rgb = hexToRgb(cleanHex);
      var luma = (299 * rgb.r + 587 * rgb.g + 114 * rgb.b) / 1000;
      var onAccent = luma > 165 ? "#18181B" : "#FFFFFF";
      var sideHex =
        "#" + toHex2(rgb.r * 0.78) + toHex2(rgb.g * 0.78) + toHex2(rgb.b * 0.78);
      var tone = TONES[toneKey] || TONES.warm;
      var corner = CORNERS[cornerKey] || CORNERS.rounded;

      var secRgb;
      if (isSecondaryAuto) {
        var baseSurface =
          toneKey === "carbon"
            ? { r: 24, g: 27, b: 32 }
            : { r: 255, g: 255, b: 255 };
        secRgb = mixRgb(baseSurface, rgb, toneKey === "carbon" ? 0.86 : 0.92);
        var autoHex = rgbToHex(secRgb);
        if (secPicker) secPicker.value = autoHex;
        if (secHex) secHex.value = autoHex;
      } else {
        var rawSec = secHex ? secHex.value.trim() : "#FFF1EB";
        var cleanSec = /^#[0-9a-fA-F]{6}$/.test(rawSec)
          ? rawSec.toUpperCase()
          : "#FFF1EB";
        secRgb = hexToRgb(cleanSec);
      }

      var secHexStr = rgbToHex(secRgb);
      var borderRgb =
        toneKey === "carbon"
          ? mixRgb({ r: 46, g: 51, b: 61 }, rgb, 0.78)
          : mixRgb(mixRgb(secRgb, rgb, 0.82), { r: 100, g: 116, b: 139 }, 0.88);
      var inputBg =
        toneKey === "carbon"
          ? "rgba(" + secRgb.r + "," + secRgb.g + "," + secRgb.b + ",0.5)"
          : "rgba(" + secRgb.r + "," + secRgb.g + "," + secRgb.b + ",0.65)";

      if (secAutoBtn) secAutoBtn.classList.toggle("active", isSecondaryAuto);
      if (secAutoInput) secAutoInput.value = isSecondaryAuto ? "1" : "0";

      pvRoot.style.setProperty("--pv-accent", cleanHex);
      pvRoot.style.setProperty(
        "--pv-accent-soft",
        "rgba(" + rgb.r + "," + rgb.g + "," + rgb.b + ",0.13)"
      );
      pvRoot.style.setProperty("--pv-sidebar", sideHex);
      pvRoot.style.setProperty("--pv-on-accent", onAccent);
      pvRoot.style.setProperty("--pv-bg", tone.bg);
      pvRoot.style.setProperty("--pv-card", tone.card);
      pvRoot.style.setProperty("--pv-surface", secHexStr);
      pvRoot.style.setProperty("--pv-input-bg", inputBg);
      pvRoot.style.setProperty("--pv-ink", tone.ink);
      pvRoot.style.setProperty("--pv-muted", tone.muted);
      pvRoot.style.setProperty("--pv-border", rgbToHex(borderRgb));
      pvRoot.style.setProperty("--pv-radius", corner.radius);
      pvRoot.style.setProperty("--pv-btn-radius", corner.btn);
      pvRoot.style.setProperty("--pv-slot-radius", corner.slot);

      applyPreviewBackground(toneKey, tone, rgb, secRgb);

      pvRoot.querySelectorAll("[data-pv-layout]").forEach(function (el) {
        var layoutMatch = el.getAttribute("data-pv-layout") === theme;
        var kind = el.getAttribute("data-pv-kind") || "booking";
        var show = layoutMatch && kind === currentPreviewPage;
        if (!show) {
          el.style.display = "none";
        } else if (theme === "sidebar") {
          el.style.display = "grid";
        } else {
          el.style.display = "flex";
        }
      });
      if (pvThemeBadge) {
        pvThemeBadge.textContent = THEME_LABELS[theme] || "Editorial Split";
      }
      if (pvChromeUrl) {
        var dom = pvChromeUrl.getAttribute("data-domain") || "";
        var slg = pvChromeUrl.getAttribute("data-slug") || "30m";
        pvChromeUrl.textContent =
          currentPreviewPage === "directory" ? dom + "/" : dom + "/" + slg;
      }
      if (pvOpenLink) {
        var slugAttr = pvChromeUrl ? pvChromeUrl.getAttribute("data-slug") || "30m" : "30m";
        if (currentPreviewPage === "directory") {
          pvOpenLink.setAttribute("href", "/");
          pvOpenLink.textContent = "/ \u2197";
        } else {
          pvOpenLink.setAttribute("href", "/" + slugAttr);
          pvOpenLink.textContent = "/" + slugAttr + " \u2197";
        }
      }
      document.querySelectorAll("[data-pv-page]").forEach(function (btn) {
        btn.classList.toggle(
          "active",
          btn.getAttribute("data-pv-page") === currentPreviewPage
        );
      });

      var displayHost =
        hostNameInput && hostNameInput.value.trim()
          ? hostNameInput.value.trim()
          : hostFallback;
      var displayInitial = displayHost.charAt(0).toUpperCase() || "A";
      var displayHeadline = hostHeadlineInput ? hostHeadlineInput.value.trim() : "";
      var displayWelcome = welcomeMsgInput ? welcomeMsgInput.value.trim() : "";
      if (avatarThumbInitial && !currentAvatarUri) {
        avatarThumbInitial.textContent = displayInitial;
      }

      pvRoot.querySelectorAll(".pv-host-name").forEach(function (el) {
        el.textContent = displayHost;
      });
      pvRoot.querySelectorAll(".pv-host-headline").forEach(function (el) {
        el.textContent = displayHeadline;
        el.style.display = displayHeadline ? "" : "none";
      });
      pvRoot.querySelectorAll(".pv-welcome-text").forEach(function (el) {
        el.textContent = displayWelcome;
        el.style.display = displayWelcome ? "" : "none";
      });
      pvRoot.querySelectorAll(".pv-avatar-slot").forEach(function (slot) {
        slot.innerHTML = "";
        if (currentAvatarUri) {
          var aImg = document.createElement("img");
          aImg.className = "pv-dir-avatar-img";
          aImg.src = currentAvatarUri;
          aImg.alt = displayHost;
          slot.appendChild(aImg);
        } else {
          var aSpan = document.createElement("span");
          aSpan.className = "pv-dir-avatar";
          aSpan.textContent = displayInitial;
          slot.appendChild(aSpan);
        }
      });

      var bName =
        brandInput && brandInput.value.trim()
          ? brandInput.value.trim()
          : "RustCal";
      var mono = computeMonogram(bName);
      var showMono = !monoCb || monoCb.checked;
      if (monoPreviewCode) monoPreviewCode.textContent = mono;
      if (logoThumbMono && !currentLogoUri) logoThumbMono.textContent = mono;

      pvRoot.querySelectorAll(".pv-brand-name").forEach(function (el) {
        el.textContent = bName;
      });
      pvRoot.querySelectorAll(".pv-logo-slot").forEach(function (slot) {
        slot.innerHTML = "";
        if (currentLogoUri) {
          var img = document.createElement("img");
          img.src = currentLogoUri;
          img.alt = bName;
          slot.appendChild(img);
        } else if (showMono) {
          var tile = document.createElement("span");
          tile.className = "pv-mono-tile";
          tile.textContent = mono;
          slot.appendChild(tile);
        }
      });

      var hideFoot = hidePowCb && hidePowCb.checked;
      pvRoot.querySelectorAll("[data-pv-footer]").forEach(function (el) {
        el.style.display = hideFoot ? "none" : "";
      });

      document.querySelectorAll("[data-swatch]").forEach(function (btn) {
        btn.classList.toggle(
          "active",
          (btn.getAttribute("data-swatch") || "").toUpperCase() === cleanHex
        );
      });
      document
        .querySelectorAll("[data-secondary-swatch]")
        .forEach(function (btn) {
          btn.classList.toggle(
            "active",
            !isSecondaryAuto &&
              (btn.getAttribute("data-secondary-swatch") || "").toUpperCase() ===
                secHexStr
          );
        });

      updateDirtyUi();
    }

    document.querySelectorAll("[data-pv-page]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        var nextPage = btn.getAttribute("data-pv-page");
        if (nextPage === "directory" || nextPage === "booking") {
          currentPreviewPage = nextPage;
          syncPreview();
        }
      });
    });

    document.querySelectorAll('input[name="root_mode"]').forEach(function (el) {
      el.addEventListener("change", function () {
        currentPreviewPage = el.value === "redirect" ? "booking" : "directory";
        syncPreview();
      });
    });

    if (hostNameInput) hostNameInput.addEventListener("input", syncPreview);
    if (hostHeadlineInput) hostHeadlineInput.addEventListener("input", syncPreview);
    if (welcomeMsgInput) welcomeMsgInput.addEventListener("input", syncPreview);

    if (avatarFileInput) {
      avatarFileInput.addEventListener("change", function () {
        var file = avatarFileInput.files && avatarFileInput.files[0];
        if (!file) return;
        if (avatarUploadErr) avatarUploadErr.style.display = "none";
        if (file.size > 5242880) {
          if (avatarUploadErr) {
            avatarUploadErr.textContent =
              "Host photo exceeds 5 MB limit. Please choose a PNG, JPG, WebP, or SVG under 5 MB.";
            avatarUploadErr.style.display = "block";
          }
          avatarFileInput.value = "";
          return;
        }
        if (avatarFileStatus) avatarFileStatus.textContent = "Optimizing photo...";
        adjustPendingImageOps(1);
        compressAvatarImage(
          file,
          function (result) {
            adjustPendingImageOps(-1);
            var outLabel = formatBytesLabel(result.outBytes);
            var label =
              result.outBytes < file.size * 0.85
                ? file.name + " · " + formatBytesLabel(file.size) + " \u2192 " + outLabel
                : file.name + " · " + outLabel;
            currentAvatarUri = result.uri;
            if (avatarDataUriInput) avatarDataUriInput.value = result.uri;
            if (avatarFilenameInput) avatarFilenameInput.value = label;
            if (clearAvatarInput) clearAvatarInput.value = "0";
            if (avatarThumbImg) {
              avatarThumbImg.src = result.uri;
              avatarThumbImg.style.display = "block";
            }
            if (avatarThumbInitial) avatarThumbInitial.style.display = "none";
            if (avatarFileStatus) avatarFileStatus.textContent = label;
            if (avatarRemoveBtn) avatarRemoveBtn.style.display = "";
            syncPreview();
          },
          function (errMsg) {
            adjustPendingImageOps(-1);
            if (avatarUploadErr) {
              avatarUploadErr.textContent = errMsg;
              avatarUploadErr.style.display = "block";
            }
            avatarFileInput.value = "";
            if (avatarFileStatus) {
              avatarFileStatus.textContent = currentAvatarUri
                ? initialState.avatarFilename || "Photo uploaded"
                : "Shown at top of your directory and booking pages.";
            }
          }
        );
      });
    }

    if (avatarRemoveBtn) {
      avatarRemoveBtn.addEventListener("click", function () {
        currentAvatarUri = "";
        if (avatarDataUriInput) avatarDataUriInput.value = "";
        if (avatarFilenameInput) avatarFilenameInput.value = "";
        if (clearAvatarInput) clearAvatarInput.value = "1";
        if (avatarFileInput) avatarFileInput.value = "";
        if (avatarThumbImg) {
          avatarThumbImg.src = "";
          avatarThumbImg.style.display = "none";
        }
        if (avatarThumbInitial) avatarThumbInitial.style.display = "inline-flex";
        if (avatarFileStatus) {
          avatarFileStatus.textContent = "Shown at top of your directory and booking pages.";
        }
        avatarRemoveBtn.style.display = "none";
        syncPreview();
      });
    }

    document
      .querySelectorAll(
        'input[name="layout_theme"], input[name="surface_tone"], input[name="corner_style"]'
      )
      .forEach(function (el) {
        el.addEventListener("change", syncPreview);
      });

    if (accentPicker && accentHex) {
      accentPicker.addEventListener("input", function () {
        accentHex.value = accentPicker.value.toUpperCase();
        syncPreview();
      });
      accentHex.addEventListener("input", function () {
        var v = accentHex.value.trim();
        if (!v.startsWith("#") && /^[0-9a-fA-F]{6}$/.test(v)) {
          v = "#" + v;
          accentHex.value = v.toUpperCase();
        }
        if (/^#[0-9a-fA-F]{6}$/.test(v)) {
          accentPicker.value = v;
          syncPreview();
        }
      });
    }

    document.querySelectorAll("[data-swatch]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        var hex = (btn.getAttribute("data-swatch") || "#903F00").toUpperCase();
        if (accentPicker) accentPicker.value = hex;
        if (accentHex) accentHex.value = hex;
        syncPreview();
      });
    });

    if (secAutoBtn) {
      secAutoBtn.addEventListener("click", function () {
        isSecondaryAuto = !isSecondaryAuto;
        syncPreview();
      });
    }

    if (secPicker && secHex) {
      secPicker.addEventListener("input", function () {
        isSecondaryAuto = false;
        secHex.value = secPicker.value.toUpperCase();
        syncPreview();
      });
      secHex.addEventListener("input", function () {
        var v = secHex.value.trim();
        if (!v.startsWith("#") && /^[0-9a-fA-F]{6}$/.test(v)) {
          v = "#" + v;
          secHex.value = v.toUpperCase();
        }
        if (/^#[0-9a-fA-F]{6}$/.test(v)) {
          isSecondaryAuto = false;
          secPicker.value = v;
          syncPreview();
        }
      });
    }

    document.querySelectorAll("[data-secondary-swatch]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        var hex = (
          btn.getAttribute("data-secondary-swatch") || "#FFF1EB"
        ).toUpperCase();
        isSecondaryAuto = false;
        if (secPicker) secPicker.value = hex;
        if (secHex) secHex.value = hex;
        syncPreview();
      });
    });

    if (bgPatternSelect) bgPatternSelect.addEventListener("change", syncPreview);
    if (bgOpacityRange) bgOpacityRange.addEventListener("input", syncPreview);

    if (bgFileInput) {
      bgFileInput.addEventListener("change", function () {
        var file = bgFileInput.files && bgFileInput.files[0];
        if (!file) return;
        if (bgUploadErr) bgUploadErr.style.display = "none";
        if (file.size > 5242880) {
          if (bgUploadErr) {
            bgUploadErr.textContent =
              "Background image exceeds 5 MB limit. Please choose an SVG, PNG, WebP, or JPG under 5 MB.";
            bgUploadErr.style.display = "block";
          }
          bgFileInput.value = "";
          return;
        }
        var reader = new FileReader();
        reader.onload = function () {
          var uri = String(reader.result || "");
          var sizeLabel =
            file.size >= 1048576
              ? (file.size / 1048576).toFixed(2) + " MB"
              : Math.max(0.1, file.size / 1024).toFixed(1) + " KB";
          var label = file.name + " · " + sizeLabel;
          currentBgUri = uri;
          if (bgDataUriInput) bgDataUriInput.value = uri;
          if (bgFilenameInput) bgFilenameInput.value = label;
          if (clearBgInput) clearBgInput.value = "0";
          if (bgPatternSelect) bgPatternSelect.value = "custom";
          if (bgFileStatus) {
            bgFileStatus.textContent = label;
            bgFileStatus.style.display = "block";
          }
          if (bgRemoveBtn) bgRemoveBtn.style.display = "";
          syncPreview();
        };
        reader.readAsDataURL(file);
      });
    }

    if (bgRemoveBtn) {
      bgRemoveBtn.addEventListener("click", function () {
        currentBgUri = "";
        if (bgDataUriInput) bgDataUriInput.value = "";
        if (bgFilenameInput) bgFilenameInput.value = "";
        if (clearBgInput) clearBgInput.value = "1";
        if (bgFileInput) bgFileInput.value = "";
        if (bgPatternSelect && bgPatternSelect.value === "custom") {
          bgPatternSelect.value = "none";
        }
        if (bgFileStatus) {
          bgFileStatus.textContent = "";
          bgFileStatus.style.display = "none";
        }
        bgRemoveBtn.style.display = "none";
        syncPreview();
      });
    }

    if (brandInput) brandInput.addEventListener("input", syncPreview);
    if (monoCb) monoCb.addEventListener("change", syncPreview);
    if (hidePowCb) hidePowCb.addEventListener("change", syncPreview);

    function compressLogoImage(file, onDone, onErr) {
      var isSvg = file.type === "image/svg+xml" || /\.svg$/i.test(file.name || "");
      if (isSvg && file.size <= 262144) {
        var reader = new FileReader();
        reader.onload = function () {
          onDone({ uri: String(reader.result || ""), outBytes: file.size });
        };
        reader.onerror = function () {
          onErr("Could not read SVG logo file.");
        };
        reader.readAsDataURL(file);
        return;
      }

      var objectUrl = URL.createObjectURL(file);
      var img = new Image();
      img.onload = function () {
        try {
          var w = img.naturalWidth || img.width || 0;
          var h = img.naturalHeight || img.height || 0;
          if (w <= 0 || h <= 0) {
            URL.revokeObjectURL(objectUrl);
            onErr("Could not decode logo image. Please try another SVG, PNG, WebP, or JPG.");
            return;
          }
          var maxDim = 256;
          var scale = Math.min(1, maxDim / Math.max(w, h));
          var targetW = Math.max(1, Math.round(w * scale));
          var targetH = Math.max(1, Math.round(h * scale));

          var curW = w > targetW * 2 ? Math.max(targetW, Math.floor(w / 2)) : targetW;
          var curH = h > targetH * 2 ? Math.max(targetH, Math.floor(h / 2)) : targetH;
          var curCanvas = document.createElement("canvas");
          curCanvas.width = curW;
          curCanvas.height = curH;
          var curCtx = curCanvas.getContext("2d");
          curCtx.imageSmoothingEnabled = true;
          curCtx.imageSmoothingQuality = "high";
          curCtx.drawImage(img, 0, 0, w, h, 0, 0, curW, curH);

          while (curW > targetW || curH > targetH) {
            var nextW = curW > targetW * 2 ? Math.floor(curW / 2) : targetW;
            var nextH = curH > targetH * 2 ? Math.floor(curH / 2) : targetH;
            var nextCanvas = document.createElement("canvas");
            nextCanvas.width = nextW;
            nextCanvas.height = nextH;
            var nextCtx = nextCanvas.getContext("2d");
            nextCtx.imageSmoothingEnabled = true;
            nextCtx.imageSmoothingQuality = "high";
            nextCtx.drawImage(curCanvas, 0, 0, curW, curH, 0, 0, nextW, nextH);
            curCanvas = nextCanvas;
            curCtx = nextCtx;
            curW = nextW;
            curH = nextH;
          }

          URL.revokeObjectURL(objectUrl);

          var uri = curCanvas.toDataURL("image/webp", 0.88);
          var encodedFormat = "webp";
          if (uri.indexOf("data:image/webp;base64,") !== 0) {
            var isOpaque = true;
            try {
              var pixels = curCtx.getImageData(0, 0, targetW, targetH).data;
              for (var i = 3; i < pixels.length; i += 4) {
                if (pixels[i] < 255) {
                  isOpaque = false;
                  break;
                }
              }
            } catch (_) {
              isOpaque = /jpe?g/i.test(file.type || file.name || "");
            }
            if (isOpaque) {
              uri = curCanvas.toDataURL("image/jpeg", 0.88);
              encodedFormat = "jpeg";
            } else {
              uri = curCanvas.toDataURL("image/png");
              encodedFormat = "png";
            }
          }

          if (uri.length > 110000 && (encodedFormat === "webp" || encodedFormat === "jpeg")) {
            uri = curCanvas.toDataURL("image/" + encodedFormat, 0.74);
          }

          onDone({ uri: uri, outBytes: estimateDataUriBytes(uri) });
        } catch (_) {
          URL.revokeObjectURL(objectUrl);
          onErr("Failed to optimize logo image. Please try another SVG, PNG, WebP, or JPG.");
        }
      };
      img.onerror = function () {
        URL.revokeObjectURL(objectUrl);
        onErr("Could not decode logo image. Please choose a valid SVG, PNG, WebP, or JPG.");
      };
      img.src = objectUrl;
    }

    if (logoFileInput) {
      logoFileInput.addEventListener("change", function () {
        var file = logoFileInput.files && logoFileInput.files[0];
        if (!file) return;
        if (logoUploadErr) logoUploadErr.style.display = "none";
        if (file.size > 5242880) {
          if (logoUploadErr) {
            logoUploadErr.textContent =
              "Logo file exceeds 5 MB limit. Please choose an SVG, PNG, WebP, or JPG under 5 MB.";
            logoUploadErr.style.display = "block";
          }
          logoFileInput.value = "";
          return;
        }
        if (logoFileStatus) logoFileStatus.textContent = "Optimizing logo...";
        adjustPendingImageOps(1);
        compressLogoImage(
          file,
          function (result) {
            adjustPendingImageOps(-1);
            var outLabel = formatBytesLabel(result.outBytes);
            var label =
              result.outBytes < file.size * 0.85
                ? file.name + " · " + formatBytesLabel(file.size) + " \u2192 " + outLabel
                : file.name + " · " + outLabel;
            currentLogoUri = result.uri;
            if (logoDataUriInput) logoDataUriInput.value = result.uri;
            if (logoFilenameInput) logoFilenameInput.value = label;
            if (clearLogoInput) clearLogoInput.value = "0";
            if (logoThumbImg) {
              logoThumbImg.src = result.uri;
              logoThumbImg.style.display = "block";
            }
            if (logoThumbMono) logoThumbMono.style.display = "none";
            if (logoFileStatus) logoFileStatus.textContent = label;
            if (logoRemoveBtn) logoRemoveBtn.style.display = "";
            syncPreview();
          },
          function (errMsg) {
            adjustPendingImageOps(-1);
            if (logoUploadErr) {
              logoUploadErr.textContent = errMsg;
              logoUploadErr.style.display = "block";
            }
            logoFileInput.value = "";
            if (logoFileStatus) {
              logoFileStatus.textContent = currentLogoUri
                ? initialState.logoFilename || "Custom logo uploaded"
                : "No custom logo uploaded";
            }
          }
        );
      });
    }

    if (logoRemoveBtn) {
      logoRemoveBtn.addEventListener("click", function () {
        currentLogoUri = "";
        if (logoDataUriInput) logoDataUriInput.value = "";
        if (logoFilenameInput) logoFilenameInput.value = "";
        if (clearLogoInput) clearLogoInput.value = "1";
        if (logoFileInput) logoFileInput.value = "";
        if (logoThumbImg) {
          logoThumbImg.src = "";
          logoThumbImg.style.display = "none";
        }
        if (logoThumbMono) logoThumbMono.style.display = "inline-flex";
        if (logoFileStatus) logoFileStatus.textContent = "No custom logo uploaded";
        logoRemoveBtn.style.display = "none";
        syncPreview();
      });
    }

    if (discardBtn) {
      discardBtn.addEventListener("click", function () {
        setRadioVal("root_mode", initialState.rootMode);
        currentPreviewPage = initialState.rootMode === "redirect" ? "booking" : "directory";
        if (hostNameInput) hostNameInput.value = initialState.hostName;
        if (hostHeadlineInput) hostHeadlineInput.value = initialState.hostHeadline;
        if (welcomeMsgInput) welcomeMsgInput.value = initialState.welcomeMessage;

        currentAvatarUri = initialState.avatarUri;
        if (avatarDataUriInput) avatarDataUriInput.value = "";
        if (avatarFilenameInput) avatarFilenameInput.value = initialState.avatarFilename;
        if (clearAvatarInput) clearAvatarInput.value = "0";
        if (avatarFileInput) avatarFileInput.value = "";
        if (avatarThumbImg) {
          avatarThumbImg.src = currentAvatarUri;
          avatarThumbImg.style.display = currentAvatarUri ? "block" : "none";
        }
        if (avatarThumbInitial) {
          avatarThumbInitial.style.display = currentAvatarUri ? "none" : "inline-flex";
        }
        if (avatarFileStatus) {
          avatarFileStatus.textContent = currentAvatarUri
            ? initialState.avatarFilename || "Photo uploaded"
            : "Shown at top of your directory and booking pages.";
        }
        if (avatarRemoveBtn) avatarRemoveBtn.style.display = currentAvatarUri ? "" : "none";

        setRadioVal("layout_theme", initialState.theme);
        setRadioVal("surface_tone", initialState.tone);
        setRadioVal("corner_style", initialState.corners);
        if (accentPicker) accentPicker.value = initialState.accentHex;
        if (accentHex) accentHex.value = initialState.accentHex;
        isSecondaryAuto = initialState.secondaryAuto;
        if (secPicker) secPicker.value = initialState.secondaryHex;
        if (secHex) secHex.value = initialState.secondaryHex;
        if (bgPatternSelect) bgPatternSelect.value = initialState.bgPattern;
        if (bgOpacityRange) bgOpacityRange.value = initialState.bgOpacity;
        if (brandInput) brandInput.value = initialState.brandName;
        if (monoCb) monoCb.checked = initialState.monogram;
        if (hidePowCb) hidePowCb.checked = initialState.hidePowered;

        currentLogoUri = initialState.logoUri;
        if (logoDataUriInput) logoDataUriInput.value = "";
        if (logoFilenameInput) logoFilenameInput.value = initialState.logoFilename;
        if (clearLogoInput) clearLogoInput.value = "0";
        if (logoFileInput) logoFileInput.value = "";
        if (logoThumbImg) {
          logoThumbImg.src = currentLogoUri;
          logoThumbImg.style.display = currentLogoUri ? "block" : "none";
        }
        if (logoThumbMono) {
          logoThumbMono.style.display = currentLogoUri ? "none" : "inline-flex";
        }
        if (logoFileStatus) {
          logoFileStatus.textContent = currentLogoUri
            ? initialState.logoFilename || "Custom logo uploaded"
            : "No custom logo uploaded";
        }
        if (logoRemoveBtn) logoRemoveBtn.style.display = currentLogoUri ? "" : "none";

        currentBgUri = initialState.bgUri;
        if (bgDataUriInput) bgDataUriInput.value = "";
        if (bgFilenameInput) bgFilenameInput.value = initialState.bgFilename;
        if (clearBgInput) clearBgInput.value = "0";
        if (bgFileInput) bgFileInput.value = "";
        if (bgFileStatus) {
          bgFileStatus.textContent = currentBgUri
            ? initialState.bgFilename || "Custom wallpaper uploaded"
            : "";
          bgFileStatus.style.display = currentBgUri ? "block" : "none";
        }
        if (bgRemoveBtn) bgRemoveBtn.style.display = currentBgUri ? "" : "none";

        syncPreview();
      });
    }

    if (appearanceForm) {
      appearanceForm.addEventListener("submit", function () {
        isSubmitting = true;
      });
    }
    if (resetForm) {
      resetForm.addEventListener("submit", function () {
        isSubmitting = true;
      });
    }

    window.addEventListener("beforeunload", function (e) {
      if (!isSubmitting && isAppearanceDirty()) {
        e.preventDefault();
        e.returnValue = "";
      }
    });

    syncPreview();
  }
})();
