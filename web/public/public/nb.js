// 置頂公告列：關閉過（cookie nb=0）就在畫面出現前藏起來，避免閃一下
try { if (/(?:^|;\s*)nb=0(?:;|$)/.test(document.cookie)) document.documentElement.classList.add("nb-off"); } catch (e) { /* 忽略 */ }
