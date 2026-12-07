export type Site = { version: string; indexable?: boolean; base_url?: string; source_url?: string };
export type Board = { name: string; title: string };
export type TopPush = { tag: string; user_id: string | null; content: string | null; masked: boolean; time_text?: string };
export type Item = {
  id: number; board: string; board_title: string; ptt_id: string; source_url: string; title: string; author: string;
  posted_ts: string; hot_at: string | null; net: number; up: number; down: number; arrow: number;
  deleted_on_ptt: boolean; published: boolean; image_count: number; images: string[];
  heat: [string, number][]; top: TopPush[];
};
export type Brief = { board: string; board_title?: string; ptt_id: string; title: string; net: number; gain?: number; up?: number; down?: number; arrow?: number };
export type Home = { site: Site; boards: Board[]; board_title?: string | null; items: Item[]; has_more: boolean; page: number; ticker: Brief[]; rising: Brief[] };
export type Push = { tag: string; user: string | null; content: string | null; time: string; masked: boolean; op?: boolean };
export type ArticleData = {
  site: Site;
  article: Omit<Item, "images" | "heat" | "top"> & { body: string | null; last_fetched_at: string | null; replies?: { after: number; text: string }[] };
  pushes: Push[]; images: string[]; heat: [string, number][]; snapshots: number; related: Brief[]; boards: Board[]; ticker: Brief[];
};
