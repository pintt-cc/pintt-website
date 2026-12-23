import ListPage, { getListProps } from "@/lib/day";

export const getServerSideProps = getListProps("thread");
export default ListPage;
