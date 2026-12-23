import ListPage, { getListProps } from "@/lib/day";

export const getServerSideProps = getListProps("month");
export default ListPage;
