import PasswordForm from "@/components/PasswordForm";
import { useMe } from "@/lib/me";

/** 第一次登入強制改密碼用；平常改密碼在「帳戶」頁 */
export default function Password() {
  const me = useMe();
  return (
    <div className="narrow">
      <h2>{me?.must_change_password ? "請先設定自己的密碼" : "修改密碼"}</h2>
      {me?.must_change_password && <p className="muted">目前是管理員給你的初始密碼，改掉之後才能使用後台。</p>}
      <PasswordForm onDone={() => { if (me?.must_change_password) window.location.href = "/"; }} />
    </div>
  );
}
