import ListPage, { getListProps } from "@/lib/day";

export const getServerSideProps = getListProps("year");
export default ListPage;
