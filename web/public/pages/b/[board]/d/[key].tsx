import ListPage, { getListProps } from "@/lib/day";

export const getServerSideProps = getListProps("day");
export default ListPage;
