-- 0064：話題別名清理（2026-12-21）。
-- 舊的合併規則：模型給的別名只要撞到同類別既有話題的任何別名就算同一個，並把所有別名加進去；
-- 一個錯的別名（「鯨寶」被誤列為兔田佩克拉）就把月野兔、月亮等不相干的寫法一路併進來。
-- 審核與清理刪掉的別名記在 alias_blocked，標註結果不會再把它加回同一個話題。

CREATE TABLE seo.alias_blocked (
    alias      text   NOT NULL,
    topic_id   bigint NOT NULL REFERENCES seo.topics(id),
    blocked_by text   NOT NULL,
    blocked_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (alias, topic_id)
);

-- 一次性清理查過哪些話題（重跑時跳過）
CREATE TABLE seo.alias_audits (
    topic_id   bigint PRIMARY KEY REFERENCES seo.topics(id),
    removed    text[] NOT NULL,
    audited_at timestamptz NOT NULL DEFAULT now()
);

GRANT DELETE ON seo.topic_aliases TO pintt_seo;
GRANT SELECT, INSERT ON seo.alias_blocked, seo.alias_audits TO pintt_seo;
GRANT SELECT ON seo.alias_blocked, seo.alias_audits TO pintt_admin;
GRANT DELETE ON seo.alias_blocked TO pintt_admin;
