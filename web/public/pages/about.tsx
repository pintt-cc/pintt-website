import type { GetServerSideProps } from "next";
import Link from "next/link";
import Layout, { SupportMail } from "@/components/Layout";
import { api, bbsFromCookie } from "@/lib/api";
import type { Site } from "@/lib/types";

import Status from "@/components/Status";

type Props = { failure?: "maintenance" | "error"; bbs: boolean; site: Site | null };

export const getServerSideProps: GetServerSideProps<Props> = async ({ req, res }) => {
  const r = await api<{ site: Site }>(req, "/api/site");
  if (r.kind === "ok") return { props: { bbs: bbsFromCookie(req), site: r.data.site } };
  const failure = r.kind === "maintenance" ? "maintenance" as const : "error" as const;
  res.statusCode = failure === "maintenance" ? 503 : 502;
  if (failure === "maintenance") res.setHeader("Retry-After", "600");
  return { props: { bbs: bbsFromCookie(req), site: null, failure } };
};

// 條款內容需與實際做法一致：公開展示期間、保存與刪除申請、瀏覽紀錄都依實際系統行為描述
export default function About({ bbs, site, failure }: Props) {
  if (failure) return <Status bbs={bbs} kind={failure} />;
  const src = site?.source_url && /^https:\/\//.test(site.source_url) ? site.source_url : null;
  return (
    <Layout title="關於、服務條款與隱私權政策 · PinTT" bbs={bbs} site={site ?? undefined}
            meta={{ path: "/about", description: "關於 PinTT：PTT 近期熱門文章整理、熱度曲線與推噓統計、服務條款、刪除遮蔽申請與隱私權政策。" }}>
      <div className="wrap layout">
        <main className="main">
          <article className="art">
            <div className="art-head"><h1>關於 PinTT</h1></div>
            <div className="art-body legal">
              <p>PinTT 整理 PTT 上的熱門文章（淨推文達一定數量），提供更好讀的閱讀介面。</p>
              <ul>
                <li><strong>學習</strong>：PinTT 是個人的學習專案，非營利、不放廣告。</li>
                <li><strong>更好用的介面</strong>：熱度曲線、推噓統計、推文整理等，讓熱門文章更容易閱讀。</li>
                <li><strong>客戶端 App 的附屬產品</strong>：本網站為 PinTT 客戶端 App 的附屬服務。</li>
              </ul>
              <p><strong>本網站與 PTT（ptt.cc）無任何關聯</strong>，不是 PTT 官方或其合作的服務。</p>
              <p>每篇文章都附上 PTT 原文連結，文章與推文的著作權屬於原作者。</p>
              {src && <p>PinTT 是開放原始碼專案（AGPL-3.0），程式碼公開在 <a href={src} rel="noopener noreferrer">GitHub</a>。</p>}
              <p>本網站使用 Claude Code 輔助開發。</p>

              <h2 id="install">加到主畫面</h2>
              <p>不用下載 App，把 PinTT 加到主畫面後，就能像 App 一樣從圖示開啟，沒有網址列。</p>
              <ul>
                <li><strong>iPhone、iPad</strong>：用 Safari 開啟本站，點「分享」，再選「加入主畫面」。</li>
                <li><strong>Android</strong>：用 Chrome 開啟本站，點右上角選單，再選「加到主畫面」或「安裝應用程式」。</li>
                <li><strong>電腦</strong>：用 Chrome 或 Edge 開啟本站，點網址列右側的安裝圖示。</li>
              </ul>
              <p>在 iPhone、iPad 上，主畫面版本與 Safari 的登入狀態是分開的，會員第一次從主畫面開啟時需要重新登入。</p>
              <h3 id="viewer">PinTT Viewer</h3>
              <p>
                <a href="https://viewer.pintt.cc" rel="noopener">PinTT Viewer</a> 是另一種看 PinTT 的方式：內容相同，但換頁更快、返回時留在原位，看過的文章離線也能讀。它沒有會員功能。
                為了做到這些，它會把你看過的文章、以及列表上預先載入的文章存在你自己的裝置（瀏覽器的儲存空間），最多 300 篇；超過 3 天沒有連線更新、或原文已從本站下架的會自動刪除。
                你可以在它的「已保存」頁一次清除。這些資料只在你的裝置上，不會傳回本站。
              </p>

              <h2 id="terms">服務條款</h2>
              <p>使用 PinTT（pintt.cc，以下稱「本站」）即表示你同意以下條款。不同意的話，請停止使用本站。</p>

              <h3>一、服務說明</h3>
              <ul>
                <li>本站整理 PTT 公開看板上的熱門文章（淨推文達一定數量），提供閱讀介面，每篇都附上 PTT 原文連結。</li>
                <li>本站是個人的學習專案，非營利、不放廣告，與 PTT（ptt.cc）無任何關聯。</li>
                <li>公開頁面展示爆文與淨推文超過 5 則的文章，不設期限。註冊會員依本站給予的權限，可以看到更多內容（例如整個看板的文章）。</li>
                <li>本站也補存開站前的 PTT 舊文章，來源是 PTT 以及其他公開的 PTT 備份網站（包括已從 PTT 過期或刪除的文章）。這些文章只擷取一次、不追蹤後續變動，也不備份其中的圖片（包括連結預覽的縮圖）。補存後會移至冷儲存，有權限的會員可搜尋並取回。</li>
                <li>本站內容不會與 PTT 即時同步，可能與原文有落差；以 PTT 原文為準。</li>
                <li>為保護 PTT 使用者，公開頁面不顯示 IP，PTT ID 只顯示部分字元，文章裡的圖片連結到原始圖床；首頁文章卡片上的小圖，為了加快載入，會用本站從備份圖片縮小製作的縮圖（只做近期公開文章，依發文時間保留 14 天後刪除，文章下架或遮蔽時立即停止提供），點開放大與文章內文仍是原始圖床的原圖。梗圖牆與梗圖頁整理推文裡多人重複使用的圖，同樣使用本站製作的縮圖，並由 AI（Anthropic 的 Claude）辨識圖上的文字、取標題與說明；不希望出現的圖可以在圖片旁直接檢舉，經處理拿掉後頁面與縮圖停止提供。本站另外備份部分文章中的圖片，原圖只在原圖失效時提供給本站給予權限的會員。</li>
                <li>連結預覽的外部縮圖會由讀者瀏覽器向圖片網站載入。含 X 貼文的文章會由讀者瀏覽器連到 X 以顯示官方嵌入內容；瀏覽器開啟省流量模式時不會自動載入。</li>
                <li>文章裡的縮網址（例如 reurl.cc、bit.ly）由本站伺服器查出實際指向的網址，顯示在連結旁邊供參考；本站只查轉址、不檢查目的網站的內容，點擊前請自行判斷。</li>
              </ul>

              <h3>二、內容與著作權</h3>
              <ul>
                <li>文章與推文的著作權屬於原作者，本站不主張任何權利，也不修改文章內容。</li>
                <li>文章內容為原作者個人意見，不代表本站立場；本站不保證內容正確、完整。</li>
                <li>著作權人或當事人認為內容侵害其權利時，可依第四條申請刪除或遮蔽。</li>
                <li>本站的程式碼以 AGPL-3.0 授權公開；網站名稱與標誌不在授權範圍內。</li>
              </ul>

              <h3>三、使用規範</h3>
              <p>使用本站時，請勿：</p>
              <ul>
                <li>以造成本站負擔的方式大量擷取本站內容。</li>
                <li>嘗試入侵、探測、干擾本站系統，或繞過流量限制、防機器人驗證、封鎖等安全措施。</li>
                <li>提出不實的刪除或遮蔽申請、冒用他人身分，或濫用申請流程騷擾他人。</li>
                <li>利用本站內容騷擾、恐嚇、誹謗他人，或蒐集、公開他人的個人資料（例如人肉搜索）。</li>
              </ul>
              <p>違反時，本站得在不另行通知的情況下限制或封鎖存取、停用帳號，必要時配合司法或行政機關調查。</p>

              <h3 id="takedown">四、刪除與遮蔽申請</h3>
              <ul>
                <li>原作者或當事人可以透過<Link href="/request">線上申請</Link>：刪除整篇文章、遮蔽某篇文章裡某個 ID 的推文（保留位置、隱藏內容），或遮蔽某個 ID 在全站的文章與推文。</li>
                <li>申請時需選擇原因並附上證明圖片。選擇「立即處理」並驗證 Email 後立即生效；選擇「審核處理」則不需驗證 Email，由人工依收到順序審核後生效。</li>
                <li>線上申請無法使用時，可以寄信至備用信箱 <SupportMail />，請附上文章網址與理由。</li>
                <li>作者在發文後 72 小時內於 PTT 刪文，本站也會自動從公開頁面移除；之後的刪除請透過上述申請處理。已被搜尋引擎或第三方快取、轉載的副本，本站無法控制。</li>
              </ul>

              <h3>五、會員帳號</h3>
              <ul>
                <li>請自行保管帳號、密碼、驗證器與復原碼。本站不保存 Email 原文，無法透過 Email 幫你重設密碼；遺失驗證器時請使用復原碼。</li>
                <li>帳號遭盜用或有安全疑慮時，請盡快聯絡本站。</li>
                <li>違反本條款的帳號，本站得暫停或停用。</li>
                <li>未滿 18 歲者，請在法定代理人同意下使用本站。部分看板的內容可能不適合未成年人閱讀。</li>
              </ul>

              <h3>六、服務變更與免責</h3>
              <ul>
                <li>本站以現狀提供服務，不保證不中斷、無錯誤或持續可用，得隨時調整、暫停或終止全部或部分服務。</li>
                <li>本站對外部連結（包括 PTT 原文、圖床、影音網站）的內容與隱私做法不負責。</li>
                <li>在法律允許的範圍內，本站對使用本站所生的損害不負賠償責任。</li>
              </ul>

              <h3>七、準據法</h3>
              <p>本條款以中華民國（臺灣）法律為準據法。</p>

              <h3>八、條款修改</h3>
              <p>本條款可能隨服務調整而修改，修改後公布於本頁；修改後繼續使用本站，即視為同意修改後的條款。</p>

              <h2 id="privacy">隱私權政策</h2>
              <p>本站只蒐集提供服務與防止濫用所需的最少資料，不出售、出租或交換任何個人資料。</p>

              <h3>一、PTT 文章資料</h3>
              <ul>
                <li>本站保存從 PTT 公開看板擷取的文章與推文。PTT 文章裡的 IP 加密保存，不在公開頁面顯示。</li>
                <li>原作者或當事人可以依服務條款第四條申請刪除或遮蔽。</li>
              </ul>

              <h3>二、瀏覽紀錄</h3>
              <ul>
                <li>為了自保與防止濫用，文章頁的瀏覽會記錄 IP（加密保存）與瀏覽器資訊，保留 30 天後自動刪除，不做其他用途。</li>
                <li>本站自己統計各類頁面（首頁、看板、文章、搜尋等）每天被看幾次、進站時的來源網站與裝置類型（手機或電腦），只存加總後的數字，不記 IP、不用 Cookie，也不記你搜尋了什麼。</li>
                <li>本站頁面沒有放第三方的流量分析或廣告追蹤程式。</li>
              </ul>

              <h3>三、線上申請</h3>
              <ul>
                <li>填寫的 Email 會加密保存，只用來寄確認信或審核結果，寄出（或確認信逾期）後即刪除；另保存無法還原的雜湊值與申請內容，用來防止濫用與處理申請。</li>
                <li>證明圖片會先移除拍攝位置等中繼資料再加密保存，只供管理員審核使用。確認信逾期未確認的申請立即刪除，其他申請在結案後依保存期限刪除（目前為 90 天）。</li>
              </ul>

              <h3>四、會員帳號</h3>
              <ul>
                <li>註冊時的 Email 只用來寄送驗證信，本站不保存 Email 原文，只保存無法還原的雜湊值以避免重複註冊；密碼以不可逆的方式保存，驗證器金鑰加密保存。</li>
                <li>登入、註冊等事件會記錄 IP 的雜湊值，用來防止濫用，保留 90 天。</li>
                <li>收藏：沒登入時，收藏的文章、梗圖與連結只存在你這個瀏覽器裡（網站資料），本站不保存；打開收藏清單時，瀏覽器會把收藏的編號送來查標題，查完就丟，不留紀錄。登入後，瀏覽器裡的收藏會匯入帳戶並保存在本站，才能在不同裝置看到；在收藏清單移除就會刪掉。</li>
                <li>要刪除帳號，請寄信至 <SupportMail />。</li>
              </ul>

              <h3>五、寄信給本站</h3>
              <ul>
                <li>寄到 support@pintt.cc 的信件由 Lark 信箱代管；本站後台會另外加密保存一份，只用來回覆與處理你的問題。</li>
              </ul>
              <h3>六、Cookie</h3>
              <ul>
                <li>登入：會員登入狀態（閒置 30 天自動登出），只用於維持登入。</li>
                <li>偏好：是否使用「BBS 風格」。</li>
                <li>沒登入時的收藏存在瀏覽器的網站資料（localStorage），不是 Cookie，不會隨每次連線送出。</li>
                <li>Cloudflare 為了安全與防機器人驗證，可能另外設定必要的 Cookie。</li>
                <li>本站不使用廣告或追蹤用的 Cookie。停用 Cookie 後仍可瀏覽公開頁面，但無法登入。</li>
              </ul>

              <h3>七、第三方服務</h3>
              <ul>
                <li>Cloudflare：網路傳輸、安全防護與防機器人驗證（Turnstile）。</li>
                <li>Resend：寄送驗證信與申請相關信件。</li>
                <li>Lark：客服信箱的收信與回信。</li>
                <li>圖床與影音網站：文章中的圖片由原始圖床直接提供（首頁卡片的縮圖由本站提供），YouTube 影片的預覽圖由 YouTube 提供，載入時對方會看到你的連線資訊（本站載入圖片時不送出來源網址；少數圖床不給沒有來源的請求看圖，例如 verb.tw，對這些只送出「pintt.cc」網域，不含文章網址）；影片要按下播放才會載入 YouTube 播放器（youtube-nocookie.com）。</li>
                <li>這些服務依各自的隱私權政策處理資料。本站伺服器位於臺灣以外，資料會經由上述服務跨境傳輸。</li>
              </ul>

              <h3>八、資料保護與備份</h3>
              <ul>
                <li>全站使用 HTTPS 加密傳輸；敏感資料（IP、Email、證明圖片、驗證器金鑰）加密保存。</li>
                <li>資料庫每天備份，備份檔一律加密，可能存放於本站主機與第三方儲存空間；備份的圖片加密後存放於第三方儲存空間，本站主機只保留近期的圖片。已刪除的資料可能在加密備份中再留存一段時間（最長約 14 天），之後隨備份輪替刪除。</li>
                <li>沒有任何系統能保證絕對安全。若發生可能影響你權益的資料外洩，本站會在本頁或網站公告說明。</li>
              </ul>

              <h3>九、資料揭露</h3>
              <p>除非依法令或司法、行政機關的正式要求，或為防止濫用、攻擊、違法行為所必要，本站不會向他人揭露個人資料。</p>

              <h3>十、政策修改與聯絡</h3>
              <p>本政策修改後公布於本頁。有任何問題，請寄信至 <SupportMail />。</p>
              <p className="muted">本頁最後更新：2026 年 12 月。</p>
            </div>
          </article>
        </main>
      </div>
    </Layout>
  );
}
