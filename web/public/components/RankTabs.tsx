// 排行頁之間的切換（爆文排行、轉貼排行）。頂端欄的「排行」進來先到轉貼排行（站長 2026-12-24 指定）
import Link from "next/link";

export default function RankTabs({ on, links = true }: { on: "links" | "fastest"; links?: boolean }) {
  return (
    <nav className="seg rank-tabs" aria-label="排行">
      {links && <Link href="/links" className={on === "links" ? "on" : ""}>轉貼排行</Link>}
      <Link href="/fastest" className={on === "fastest" ? "on" : ""}>爆文排行</Link>
    </nav>
  );
}
