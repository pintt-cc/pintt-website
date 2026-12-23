// 看板「全部」文章（不需登入；會員依權限看到更多）：/b/Gossiping/all
import HomePage, { getHomeProps } from "@/lib/home";
import type { GetServerSideProps } from "next";

export const getServerSideProps: GetServerSideProps = (ctx) => getHomeProps({ ...ctx, query: { ...ctx.query, view: "all" } });
export default HomePage;
