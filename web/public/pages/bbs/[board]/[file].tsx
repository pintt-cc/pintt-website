// PTT 原文網址的對應：把 https://www.ptt.cc/bbs/看板/M.xxx.A.xxx.html 的 ptt 換成 pintt，
// 就轉到本站同一篇文章（能不能看仍依公開期間與會員權限）；看板首頁 index.html 轉到看板頁。
import type { GetServerSideProps } from "next";

const BOARD = /^[A-Za-z0-9_-]{1,32}$/;
const ARTICLE = /^(M\.\d{9,11}\.A\.[0-9A-F]{3})\.html$/i;

export const getServerSideProps: GetServerSideProps = async ({ params }) => {
  const board = String(params?.board ?? "");
  const file = String(params?.file ?? "");
  if (!BOARD.test(board)) return { notFound: true };
  const m = ARTICLE.exec(file);
  if (m) {
    const pid = m[1].replace(/\.A\.([0-9a-f]{3})$/i, (_, h: string) => `.A.${h.toUpperCase()}`);
    return { redirect: { destination: `/a/${board}/${pid}`, permanent: true } };
  }
  if (/^index\d*\.html$/.test(file)) return { redirect: { destination: `/b/${board}`, permanent: true } };
  return { notFound: true };
};

export default function PttLink() {
  return null;
}
