import { createContext, useContext } from "react";

export type Me = { id: number; username: string; display_name?: string | null; role: "super" | "reviewer" | "observer"; must_change_password: boolean };
export const MeContext = createContext<Me | null>(null);
export const useMe = () => useContext(MeContext);
export const RANK = { observer: 0, reviewer: 1, super: 2 } as const;
export const can = (me: Me | null, role: keyof typeof RANK) => !!me && RANK[me.role] >= RANK[role];
