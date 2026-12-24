// Phones and tablets cannot run Sarko: instead of offering a download, ask the visitor
// to open the download page on their computer and help them send the link there.
(function () {
  var ua = navigator.userAgent;
  var mobile = /Android|iPhone|iPad|iPod/i.test(ua) ||
    (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1) ||
    (navigator.userAgentData && navigator.userAgentData.mobile);
  if (!mobile) return;
  document.documentElement.classList.add("mobile");

  var zh = document.documentElement.lang === "zh-CN";
  var t = zh ? {
    title: "Sarko 运行于 Windows", body: "暂无手机或平板版本。请在电脑上打开此页面下载：",
    share: "分享链接", copy: "复制链接", email: "邮件发送链接", close: "关闭",
    subject: "下载 Sarko", copied: "已复制", failed: "复制失败"
  } : {
    title: "Sarko runs on Windows", body: "There is no version for phones or tablets. Open this page on your computer to download it:",
    share: "Share link", copy: "Copy link", email: "Email link", close: "Close",
    subject: "Download Sarko", copied: "Copied", failed: "Copy failed"
  };
  var path = zh ? "/zh/download/" : "/download/";
  var url = "https://sarko.kabeers.network" + path;
  var dialog;

  function build() {
    dialog = document.createElement("dialog");
    dialog.className = "send-to-pc";
    dialog.innerHTML =
      '<h2>' + t.title + '</h2>' +
      '<p>' + t.body + '</p>' +
      '<p class="send-url">' + url.replace("https://", "") + '</p>' +
      '<div class="send-actions">' +
      (navigator.share ? '<button type="button" class="button primary" data-act="share">' + t.share + '</button>' : '') +
      '<button type="button" class="button" data-act="copy">' + t.copy + '</button>' +
      '<a class="button" href="mailto:?subject=' + encodeURIComponent(t.subject) +
      '&body=' + encodeURIComponent(url) + '">' + t.email + '</a>' +
      '<button type="button" class="button" data-act="close">' + t.close + '</button>' +
      '</div>';
    dialog.addEventListener("click", function (e) {
      if (e.target === dialog) return dialog.close();
      var act = e.target.getAttribute && e.target.getAttribute("data-act");
      if (act === "close") dialog.close();
      if (act === "share") navigator.share({ title: t.subject, url: url }).catch(function () {});
      if (act === "copy") {
        var btn = e.target;
        (navigator.clipboard ? navigator.clipboard.writeText(url) : Promise.reject())
          .then(function () { btn.textContent = t.copied; }, function () { btn.textContent = t.failed; });
      }
    });
    document.body.appendChild(dialog);
  }

  document.addEventListener("click", function (e) {
    var a = e.target.closest && e.target.closest("a[href]");
    if (!a) return;
    var href = a.getAttribute("href");
    // The header button and release links are download actions; the Download page itself stays readable.
    if (a.closest("header") && href === path || href.indexOf("/sarko/releases") !== -1) {
      e.preventDefault();
      if (!dialog) build();
      dialog.showModal();
    }
  });
})();
