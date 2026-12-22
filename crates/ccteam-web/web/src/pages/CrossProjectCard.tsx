import { useEffect, useState } from "react";
import { ArrowLeftRight } from "lucide-react";
import { Card, CardContent, CardHeader, CardTitle, Combobox, Label } from "../components/ui";
import { useProjectsStore } from "../hooks/useProjectsStore";
import {
  getCrossProject,
  putCrossProject,
  type CrossProjectDoc,
} from "../lib/crossProjectApi";
import { makeT, type Lang } from "../lib/i18n";

/** Issue #264 — per project: may the owner's other projects read its sessions
 *  (on by default), and which of them may send to them (none by default). Every
 *  login sees it for their own projects; the daemon enforces it. */
export function CrossProjectCard({ lang, className }: { lang: Lang; className?: string }) {
  const t = makeT(lang);
  const { projects } = useProjectsStore();
  const slugs = (projects ?? []).map((project) => project.slug);
  const [picked, setPicked] = useState("");
  const slug = slugs.includes(picked) ? picked : (slugs[0] ?? "");

  return (
    <Card data-testid="access-cross-project" className={className}>
      <CardHeader>
        <ArrowLeftRight />
        <CardTitle>{t("accessCrossTitle")}</CardTitle>
      </CardHeader>
      <CardContent className="flex flex-col gap-3">
        <p className="text-xs text-text-muted">{t("accessCrossDesc")}</p>
        <div className="flex max-w-sm flex-col gap-1">
          <Label>{t("accessCrossProject")}</Label>
          <Combobox
            data-testid="access-cross-target"
            name="cross-project-target"
            ariaLabel={t("accessCrossProject")}
            value={slug}
            onChange={setPicked}
            options={slugs.map((value) => ({ value, label: value }))}
          />
        </div>
        {slug ? <ProjectAccess key={slug} slug={slug} lang={lang} /> : null}
      </CardContent>
    </Card>
  );
}

/** One project's settings. Keyed by slug, so an answer for the project picked
 *  before can never land on the one picked now. Each tick saves. */
function ProjectAccess({ slug, lang }: { slug: string; lang: Lang }) {
  const t = makeT(lang);
  const [doc, setDoc] = useState<CrossProjectDoc | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    getCrossProject(slug)
      .then((loaded) => {
        if (!cancelled) setDoc(loaded);
      })
      .catch((cause) => {
        if (!cancelled) setError(messageOf(cause, makeT(lang)("accessCrossLoadFailed")));
      });
    return () => {
      cancelled = true;
    };
  }, [slug, lang]);

  const save = async (next: Pick<CrossProjectDoc, "read" | "send_from">) => {
    setBusy(true);
    setError(null);
    try {
      // What is shown afterwards is what the daemon says it saved.
      setDoc(await putCrossProject(slug, next));
    } catch (cause) {
      setError(messageOf(cause, t("accessCrossSaveFailed")));
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      {error ? (
        <p role="alert" data-testid="access-cross-error" className="text-xs text-status-error">
          {error}
        </p>
      ) : null}
      {doc === null && !error ? <p className="text-xs text-text-dim">{t("loading")}</p> : null}
      {doc ? (
        <>
          <CheckRow
            testId="access-cross-read"
            label={t("accessCrossRead")}
            checked={doc.read}
            disabled={busy}
            onChange={(read) => void save({ read, send_from: doc.send_from })}
          />
          <fieldset className="flex flex-col gap-2">
            <legend className="text-xs text-text-secondary">{t("accessCrossSend")}</legend>
            <p className="text-xs text-text-dim">
              {doc.projects.length > 0 ? t("accessCrossSendHint") : t("accessCrossNone")}
            </p>
            <div className="grid max-h-72 gap-2 overflow-y-auto sm:grid-cols-2 xl:grid-cols-3">
              {doc.projects.map((source) => (
                <CheckRow
                  key={source}
                  testId={`access-cross-send-${source}`}
                  label={source}
                  checked={doc.send_from.includes(source)}
                  disabled={busy}
                  onChange={(allowed) =>
                    void save({
                      read: doc.read,
                      send_from: allowed
                        ? [...doc.send_from, source]
                        : doc.send_from.filter((slug) => slug !== source),
                    })
                  }
                />
              ))}
            </div>
          </fieldset>
        </>
      ) : null}
    </>
  );
}

function CheckRow({
  testId,
  label,
  checked,
  disabled,
  onChange,
}: {
  testId: string;
  label: string;
  checked: boolean;
  disabled: boolean;
  onChange: (checked: boolean) => void;
}) {
  return (
    <label className="flex min-w-0 items-center gap-2 text-xs text-text-secondary">
      <input
        type="checkbox"
        data-testid={testId}
        className="accent-brand-500"
        checked={checked}
        disabled={disabled}
        onChange={(event) => onChange(event.target.checked)}
      />
      <span className="truncate">{label}</span>
    </label>
  );
}

function messageOf(cause: unknown, fallback: string): string | null {
  if (cause instanceof Error && cause.message === "UNAUTHENTICATED") return null;
  return `${fallback}: ${cause instanceof Error ? cause.message : String(cause)}`;
}
