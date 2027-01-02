import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { Languages } from "lucide-react";
import { initialize, signIn, takeMailSignIn, type Client } from "./auth";
import { finishRedirect } from "./ruleAuth";
import { labels } from "./labels";
import { Mailbox } from "./Mailbox";
import logo from "../../website/logo.svg";
import "./mail.css";
import "./app.css";
import "./rules.css";

function App() {
  const [lang, setLang] = useState<"en" | "ar">(() =>
    localStorage.getItem("bareed.lang") === "ar" ||
    (!localStorage.getItem("bareed.lang") &&
      navigator.language.startsWith("ar"))
      ? "ar"
      : "en",
  );
  const t = labels[lang];
  const [client, setClient] = useState<Client | null>();
  const [failed, setFailed] = useState(false);
  const [loading, setLoading] = useState(true);
  useEffect(() => {
    document.documentElement.lang = lang;
    document.documentElement.dir = lang === "ar" ? "rtl" : "ltr";
  }, [lang]);
  useEffect(() => {
    async function start() {
      const mailSignIn = takeMailSignIn();
      const app = await initialize();
      setClient(app);
      if (app) {
        const response = await finishRedirect(app);
        if (response?.account) app.setActiveAccount(response.account);
        else if (!response && app.getActiveAccount() &&
          mailSignIn === app.getConfiguration().auth.clientId)
          await signIn(app);
      }
    }
    start()
      .catch(() => setFailed(true))
      .finally(() => setLoading(false));
  }, []);
  function login() {
    if (!client) {
      location.reload();
      return;
    }
    setLoading(true);
    signIn(client).catch(() => {
      setLoading(false);
      setFailed(true);
    });
  }
  const toggle = (
    <button
      className="top-chip"
      aria-label={t.language}
      onClick={() => {
        const next = lang === "ar" ? "en" : "ar";
        localStorage.setItem("bareed.lang", next);
        setLang(next);
      }}
    >
      <Languages />
      <span>{t.language}</span>
    </button>
  );
  const account = client?.getActiveAccount();
  if (!loading && !failed && client && account)
    return (
      <Mailbox
        key={account.homeAccountId}
        {...{ client, account, t, lang, toggle, login, logo }}
      />
    );
  return (
    <main className="signout-overlay open">
      <section className="signout-card">
        <img className="brand-logo" src={logo} alt="" />
        <h1 className="signout-title">{t.brand}</h1>
        <p role="status" className="signout-sub">
          {loading
            ? t.loading
            : failed
              ? t.authError
              : client
                ? t.personal
                : t.setup}
        </p>
        <button
          className="compose-btn"
          disabled={loading || client === null}
          onClick={login}
        >
          {t.signIn}
        </button>
        {toggle}
      </section>
    </main>
  );
}
createRoot(document.getElementById("root")!).render(<App />);
