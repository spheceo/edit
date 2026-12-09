import { Languages } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useMemo } from "react";

import { LANGUAGE_NAMES, languageName, languagesOf, ORIGINAL, untranslated } from "@edit/types/languages";

import { api } from "../lib/api";
import { useEditor } from "../lib/store";
import { toggleMenu, type MenuItem } from "./ContextMenu";
import { cx } from "./ui";

/**
 * The edit's languages (Dec 9, Sphe: "as easily as we toggle between v1 and what not, we toggle between languages of
 * the project"). One project and one timeline: another language is what each clip says in it (subtitles, captions,
 * titles, notes, the narration's takes), made by the server's languages.ts. The viewer plays the language picked here
 * and Export saves it. Quiet until there's a language: an icon to add one; then the language shown ("EN", "ES"), its
 * menu switching between them and adding another. A language being made fills a ring as its clips come in.
 */
export function LanguageSwitch() {
  const project = useEditor((state) => state.project);
  const language = useEditor((state) => state.language);
  const { running, failed } = useEditor((state) => state.languageState);
  const id = project?.id;

  // What's being made when the page opens (a translation started before, or by the agent).
  useEffect(() => {
    if (id === undefined) return;
    api.languages(id).then((state) => { if (useEditor.getState().project?.id === id) useEditor.setState({ languageState: state }); }).catch(() => {});
  }, [id]);

  const have = useMemo(() => (project === null ? [] : languagesOf(project)), [project]);
  // How far along each language being made is: its clips up to date out of all that say something.
  const progress = useMemo(() => {
    if (project === null || running.length === 0) return {} as Record<string, number>;
    const total = untranslated({ ...project, languages: {} }, "-").length || 1;
    return Object.fromEntries(running.map((code) => [code, 1 - untranslated(project, code).length / total]));
  }, [project, running]);

  // A language taken off the project (or never there) shows the edit's own.
  useEffect(() => {
    if (language !== ORIGINAL && !have.includes(language) && !running.includes(language)) useEditor.setState({ language: ORIGINAL });
  }, [language, have, running]);

  if (project === null) return null;
  const pick = (code: string) => useEditor.setState({ language: code });
  const add = (code: string) => {
    void api
      .addLanguage(project.id, code)
      .then((state) => useEditor.setState({ languageState: state, language: code }))
      .catch((error: unknown) => useEditor.getState().toastError(error, "adding the language"));
  };
  const shown = [...new Set([...have, ...running])].sort();
  const addable = Object.keys(LANGUAGE_NAMES).filter((code) => code !== ORIGINAL && !shown.includes(code));
  const hint = (code: string) =>
    running.includes(code) ? `${Math.round((progress[code] ?? 0) * 100)}%` : failed[code] !== undefined ? "Failed" : undefined;

  const open = (button: HTMLElement) => {
    const items: MenuItem[] = [
      { label: languageName(ORIGINAL), checked: language === ORIGINAL, onSelect: () => pick(ORIGINAL) },
      ...shown.map((code): MenuItem => {
        const said = hint(code);
        return { label: languageName(code), checked: language === code, ...(said === undefined ? {} : { hint: said }), onSelect: () => (failed[code] !== undefined ? add(code) : pick(code)) };
      }),
      ...(addable.length === 0 ? [] : [{ separator: true } as const, { label: "Add language", submenu: addable.map((code): MenuItem => ({ label: languageName(code), onSelect: () => add(code) })) }]),
    ];
    toggleMenu(button, items, { width: 190 });
  };

  const going = running.includes(language) ? (progress[language] ?? 0) : null;
  if (shown.length === 0) {
    return (
      <button
        type="button"
        title="Languages"
        aria-label="Languages"
        onClick={(event) => open(event.currentTarget)}
        className="inline-flex size-7 items-center justify-center rounded-md text-muted transition-[background,color,transform] duration-150 hover:bg-hover hover:text-fg active:scale-90"
      >
        <Languages size={15} />
      </button>
    );
  }
  return (
    <button
      type="button"
      title={languageName(language)}
      aria-label={`Language: ${languageName(language)}`}
      onClick={(event) => open(event.currentTarget)}
      className={cx(
        "relative inline-flex h-7 min-w-9 items-center justify-center gap-1 rounded-md px-2 text-[12px] font-semibold tracking-wide transition-[background,color,transform] duration-150 active:scale-95",
        language === ORIGINAL ? "text-muted hover:bg-hover hover:text-fg" : "bg-active text-fg",
      )}
    >
      <AnimatePresence mode="popLayout" initial={false}>
        <motion.span key={language} initial={{ opacity: 0, y: 4 }} animate={{ opacity: 1, y: 0 }} exit={{ opacity: 0, y: -4 }} transition={{ duration: 0.14 }}>
          {language.toUpperCase()}
        </motion.span>
      </AnimatePresence>
      {going !== null && <Ring value={going} />}
    </button>
  );
}

/** How much of a language being made is in. */
function Ring({ value }: { value: number }) {
  const r = 5;
  const around = 2 * Math.PI * r;
  return (
    <svg width="14" height="14" viewBox="0 0 14 14" className="-mr-0.5 text-muted" aria-hidden>
      <circle cx="7" cy="7" r={r} fill="none" stroke="currentColor" strokeOpacity="0.25" strokeWidth="2" />
      <motion.circle
        cx="7"
        cy="7"
        r={r}
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        strokeLinecap="round"
        strokeDasharray={around}
        animate={{ strokeDashoffset: around * (1 - Math.max(0.04, Math.min(1, value))) }}
        transition={{ duration: 0.4, ease: "easeOut" }}
        transform="rotate(-90 7 7)"
      />
    </svg>
  );
}
