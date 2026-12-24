// 排行頁之間的切換（轉貼排行、最快爆文）
import Link from "next/link";

export default function RankTabs({ on, links = true }: { on: "links" | "fastest"; links?: boolean }) {
  return (
    <nav className="seg rank-tabs" aria-label="排行">
      {links && <Link href="/links" className={on === "links" ? "on" : ""}>轉貼排行</Link>}
      <Link href="/fastest" className={on === "fastest" ? "on" : ""}>最快爆文</Link>
    </nav>
  );
}
