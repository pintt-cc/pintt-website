import ListPage, { getListProps } from "@/lib/day";

export const getServerSideProps = getListProps("cat");
export default ListPage;
