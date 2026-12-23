import ListPage, { getListProps } from "@/lib/day";

export const getServerSideProps = getListProps("topic");
export default ListPage;
