export type Site = { version: string; memes?: boolean; links?: boolean; indexable?: boolean; base_url?: string; source_url?: string };
export type Board = { name: string; title: string };
/** 梗圖牆：一張圖與最近的使用紀錄（新的在前） */
export type MemeUse = { board: string; board_title: string; ptt_id: string; title: string; at: string; tag: string; user: string; text: string };
export type Meme = {
  id: string;
  /** 梗圖頁編號（/meme/<page>） */
  page: number;
  /** AI 辨識：圖上的文字、標題、說明、標籤；還沒辨識的是空的 */
  text: string; title: string; description: string; tags: string[];
  url: string; width: number; height: number; animated: boolean; thumb: string | null; users: number; articles: number; last_at: string; uses: MemeUse[];
};
export type MemePage = {
  site: Site; indexable: boolean; nav_boards: Board[]; similar: Meme[];
  meme: Meme & { added_at: string; first_at: string | null; url_count: number; urls: { url: string; n: number; last_at: string }[] };
};
export type Memes = {
  site: Site; range: string; sort: string; board: string | null; q: string; min_articles: number; min_users: number; page: number; total: number; has_more: boolean;
  items: Meme[]; boards: (Board & { n: number })[]; nav_boards: Board[];
};
/** 轉貼排行的一個連結：預覽卡片 + 在討論它的文章（推文多的在前） */
export type SharedLink = {
  id: number; url: string; title: string; description: string | null; site: string | null; img: string | null; ext?: boolean; w: number | null; h: number | null;
  n: number; heat: number; boards: number; first: string; last: string;
  articles: SharedArticle[];
};
/** 貼了這個連結的一篇文章 */
export type SharedArticle = { board: string; board_title: string; ptt_id: string; title: string; net: number; up: number; down: number; arrow: number; posted_ts: string };
/** 連結頁（/link/<代號>） */
export type LinkPage = { site: Site; link: SharedLink & { host: string }; indexable: boolean; related: SharedLink[]; nav_boards: Board[] };
export type SharedLinks = {
  site: Site; range: string; sort: string; board: string | null; page: number; total: number; has_more: boolean;
  items: SharedLink[]; boards: (Board & { n: number })[]; nav_boards: Board[];
};
/** 連結預覽（Open Graph）；img 是本站轉存的縮圖網址 */
/** 縮網址 → 實際網址 */
export type ShortLink = { url: string; final: string };
export type Preview = { url: string; title: string | null; description: string | null; site: string | null; img: string | null; ext?: boolean; w: number | null; h: number | null };
export type TopPush = { tag: string; user_id: string | null; content: string | null; masked: boolean; time_text?: string };
export type Item = {
  /** 即時熱門：最近一小時淨推文增加多少（只有 sort=trend 有） */
  gain?: number;
  id: number; board: string; board_title: string; ptt_id: string; source_url: string; title: string; author: string;
  posted_ts: string; hot_at: string | null; net: number; up: number; down: number; arrow: number;
  deleted_on_ptt: boolean; published: boolean; image_count: number; images: string[];
  /** 話題頁：這個話題是文章主角 */
  topic_main?: boolean;
  /** 各圖長寬比（寬／高，和 images 同順序；0 = 不知道） */
  ratios?: number[];
  /** 跳過各板模板與引文後的約 3 行內文預覽 */
  excerpt?: string | null;
  /** 本站做的卡片縮圖，和 images 同順序（沒有的是 null；只有公開首頁有） */
  thumbs?: (string | null)[];
  /** 連結預覽卡片的縮圖（本站轉存）：src 是縮圖、href 是連結 */
  previews?: { src: string; href: string; site: string | null }[];
  heat: [string, number][]; top: TopPush[];
};
export type Brief = { board: string; board_title?: string; ptt_id: string; title: string; net: number; gain?: number; up?: number; down?: number; arrow?: number; hot?: boolean; posted_ts?: string };
/** 推文重點（Claude 整理的「鄉民怎麼說」） */
export type Digest = { summary: string; views: { label: string; text: string; share: string }[] };
export type Home = { site: Site; indexable?: boolean | null; boards: Board[]; board_title?: string | null; categories?: { c: string; n: number }[]; total?: number; items: Item[]; has_more: boolean; page: number; pages?: number; ticker: Brief[]; rising: Brief[]; topic?: TopicInfo | null; trending_topics?: TopicCount[]; thread?: { root: string; title: string; n: number } | null };
export type TopicCount = { t: string; n: number };
/** 話題頁的補充資訊 */
export type TopicInfo = { kind: string; n: number; first: string | null; last: string | null; boards: { board: string; board_title: string; n: number }[]; related: { t: string }[]; indexable: boolean | null };
export type Push = { tag: string; user: string | null; content: string | null; time: string; masked: boolean; op?: boolean };
export type ArticleData = {
  site: Site;
  indexable?: boolean;
  article: Omit<Item, "images" | "heat" | "top"> & { body: string | null; last_fetched_at: string | null; replies?: { after: number; text: string }[] };
  pushes: Push[]; images: string[]; videos?: string[]; image_direct?: Record<string, string>; memes?: Record<string, number>; heat: [string, number][]; snapshots: number; related: Brief[]; headlines?: Brief[]; topics?: { t: string; n: number }[]; previews?: Preview[]; shortlinks?: ShortLink[]; boards: Board[]; ticker: Brief[];
  /** 討論串（同看板、同標題的原文與回文；只有這一篇時是 null） */
  thread?: { root: string; n: number; items: Brief[] } | null;
  prev?: Brief | null; next?: Brief | null;
  same_topic?: { t: string; items: Brief[] } | null;
  digest?: Digest | null;
  /** 爬升最快：最近一小時推文增加最多的文章（不含本篇與每天固定的例行文） */
  rising?: Brief[];
};
/** 看板數據頁列的最快爆文：mins = 發文後幾分鐘淨推文到 hot_net */
export type FastItem = { id: number; board: string; board_title: string; ptt_id: string; title: string; posted_ts: string; net: number; up: number; down: number; mins: number };
/** 爆文排行的一篇：和列表卡片一樣的資料，加上名次與幾分鐘爆 */
export type HotRankItem = Item & { mins: number; rank: number };
export type Fastest = {
  site: Site; range: string; sort: string; board: string | null; hot_net: number; page: number; total: number; has_more: boolean;
  items: HotRankItem[]; boards: (Board & { n: number })[]; nav_boards: Board[];
};
/** 看板數據（近 days_span 天的公開文章；時間是台北時間） */
export type BoardStats = {
  site: Site; nav_boards: Board[]; board: string; board_title: string; days_span: number; from: string; to: string;
  total: number; hot: number; indexable: boolean; avg_net: number; median_net: number; avg_pushes: number;
  days: { d: string; n: number; hot: number }[]; hours: number[];
  categories: { c: string; n: number }[]; topics: TopicCount[]; fastest: FastItem[]; links: SharedLink[];
};
