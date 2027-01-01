import { useEffect, useState } from "react";

const STORAGE_KEY = "fictil.widget-notes.v1";

interface NoteState {
  title: string;
  body: string;
  updatedAt: string;
}

function loadInitialNote(): NoteState {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<NoteState>;
      return {
        title: typeof parsed.title === "string" ? parsed.title : "Quick Notes",
        body: typeof parsed.body === "string" ? parsed.body : "",
        updatedAt: typeof parsed.updatedAt === "string" ? parsed.updatedAt : "",
      };
    }
  } catch {
    // Ignore restricted or corrupt storage.
  }
  return {
    title: "Quick Notes",
    body: "",
    updatedAt: "",
  };
}

export default function App() {
  const [note, setNote] = useState<NoteState>(loadInitialNote);

  useEffect(() => {
    try {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(note));
    } catch {
      // Ignore storage quota errors.
    }
  }, [note]);

  const updateNote = (patch: Partial<NoteState>) => {
    const now = new Date();
    const stamp = `${String(now.getHours()).padStart(2, "0")}:${String(
      now.getMinutes(),
    ).padStart(2, "0")}`;
    setNote((prev) => ({ ...prev, ...patch, updatedAt: stamp }));
  };

  return (
    <main
      style={{
        display: "flex",
        flexDirection: "column",
        width: "100%",
        height: "100%",
        padding: "30px 14px 12px",
        borderRadius: 16,
        background: "var(--fictil-glass-tint, rgba(250, 245, 240, 0.82))",
        color: "var(--fictil-ink, #231814)",
        border: "1px solid var(--fictil-border, rgba(184, 74, 39, 0.22))",
        backdropFilter: "blur(18px) saturate(140%)",
        WebkitBackdropFilter: "blur(18px) saturate(140%)",
        boxShadow: "inset 0 1px 0 rgba(255, 255, 255, 0.35)",
      }}
    >
      <header
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          gap: 8,
          marginBottom: 8,
          paddingBottom: 6,
          borderBottom: "1px solid var(--fictil-border, rgba(184, 74, 39, 0.16))",
        }}
      >
        <input
          type="text"
          value={note.title}
          onChange={(e) => updateNote({ title: e.target.value })}
          aria-label="Note title"
          style={{
            flex: 1,
            minWidth: 0,
            border: "none",
            outline: "none",
            background: "transparent",
            color: "inherit",
            fontSize: 13,
            fontWeight: 700,
            letterSpacing: "0.01em",
          }}
        />
        <span
          style={{
            fontSize: 11,
            opacity: 0.65,
            whiteSpace: "nowrap",
            fontVariantNumeric: "tabular-nums",
          }}
        >
          {note.updatedAt || "Saved"}
        </span>
      </header>

      <textarea
        value={note.body}
        onChange={(e) => updateNote({ body: e.target.value })}
        placeholder="Jot down ideas, todos, or snippets… Press Alt+K to customize this widget with AI."
        style={{
          flex: 1,
          width: "100%",
          resize: "none",
          border: "none",
          outline: "none",
          background: "transparent",
          color: "inherit",
          fontSize: 13,
          lineHeight: 1.55,
          fontFamily: "inherit",
        }}
      />

      <footer
        style={{
          display: "flex",
          alignItems: "center",
          justifyContent: "space-between",
          marginTop: 6,
          fontSize: 11,
          opacity: 0.62,
        }}
      >
        <span>{note.body.length} chars</span>
        {note.body.length > 0 && (
          <button
            type="button"
            onClick={() => updateNote({ body: "" })}
            style={{
              border: "none",
              background: "transparent",
              color: "var(--fictil-accent, #b84a27)",
              fontSize: 11,
              fontWeight: 600,
              cursor: "pointer",
              padding: "2px 4px",
            }}
          >
            Clear
          </button>
        )}
      </footer>
    </main>
  );
}
