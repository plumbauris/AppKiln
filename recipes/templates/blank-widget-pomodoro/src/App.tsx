import { useEffect, useState } from "react";

type ModeKey = "focus" | "short" | "long";

const PRESETS: Record<ModeKey, { label: string; seconds: number }> = {
  focus: { label: "Focus", seconds: 25 * 60 },
  short: { label: "Short", seconds: 5 * 60 },
  long: { label: "Long", seconds: 15 * 60 },
};

const COUNT_KEY = "fictil.widget-pomodoro.completed";

function loadCompleted(): number {
  try {
    const raw = Number(localStorage.getItem(COUNT_KEY) ?? "0");
    return Number.isFinite(raw) && raw >= 0 ? Math.floor(raw) : 0;
  } catch {
    return 0;
  }
}

function playGentleChime() {
  try {
    const AudioCtx =
      window.AudioContext ||
      (window as unknown as { webkitAudioContext?: typeof AudioContext })
        .webkitAudioContext;
    if (!AudioCtx) return;
    const ctx = new AudioCtx();
    const osc = ctx.createOscillator();
    const gain = ctx.createGain();
    osc.type = "sine";
    osc.frequency.setValueAtTime(587.33, ctx.currentTime);
    osc.frequency.exponentialRampToValueAtTime(880, ctx.currentTime + 0.25);
    gain.gain.setValueAtTime(0.08, ctx.currentTime);
    gain.gain.exponentialRampToValueAtTime(0.0001, ctx.currentTime + 0.65);
    osc.connect(gain);
    gain.connect(ctx.destination);
    osc.start();
    osc.stop(ctx.currentTime + 0.7);
  } catch {
    // Audio playback may be unavailable in headless environments.
  }
}

export default function App() {
  const [mode, setMode] = useState<ModeKey>("focus");
  const [remaining, setRemaining] = useState<number>(PRESETS.focus.seconds);
  const [running, setRunning] = useState(false);
  const [completed, setCompleted] = useState<number>(loadCompleted);

  useEffect(() => {
    try {
      localStorage.setItem(COUNT_KEY, String(completed));
    } catch {
      // Ignore storage errors.
    }
  }, [completed]);

  useEffect(() => {
    if (!running) return;
    const id = window.setInterval(() => {
      setRemaining((prev) => {
        if (prev <= 1) {
          setRunning(false);
          if (mode === "focus") {
            setCompleted((c) => c + 1);
          }
          playGentleChime();
          return 0;
        }
        return prev - 1;
      });
    }, 1000);
    return () => window.clearInterval(id);
  }, [running, mode]);

  const total = PRESETS[mode].seconds;
  const progress = total > 0 ? (total - remaining) / total : 0;
  const mins = String(Math.floor(remaining / 60)).padStart(2, "0");
  const secs = String(remaining % 60).padStart(2, "0");

  const radius = 56;
  const circumference = 2 * Math.PI * radius;
  const dashOffset = circumference * (1 - progress);

  const selectMode = (next: ModeKey) => {
    setMode(next);
    setRunning(false);
    setRemaining(PRESETS[next].seconds);
  };

  return (
    <main
      style={{
        display: "flex",
        flexDirection: "column",
        alignItems: "center",
        justifyContent: "space-between",
        width: "100%",
        height: "100%",
        padding: "30px 14px 14px",
        borderRadius: 18,
        background: "var(--fictil-glass-tint, rgba(250, 245, 240, 0.84))",
        color: "var(--fictil-ink, #231814)",
        border: "1px solid var(--fictil-border, rgba(184, 74, 39, 0.22))",
        backdropFilter: "blur(18px) saturate(140%)",
        WebkitBackdropFilter: "blur(18px) saturate(140%)",
        boxShadow: "inset 0 1px 0 rgba(255, 255, 255, 0.35)",
      }}
    >
      <div style={{ display: "flex", gap: 4 }}>
        {(Object.keys(PRESETS) as ModeKey[]).map((key) => {
          const active = key === mode;
          return (
            <button
              key={key}
              type="button"
              onClick={() => selectMode(key)}
              style={{
                border: "none",
                borderRadius: 999,
                padding: "4px 10px",
                fontSize: 11,
                fontWeight: 600,
                cursor: "pointer",
                background: active
                  ? "var(--fictil-accent, #b84a27)"
                  : "rgba(128, 128, 128, 0.14)",
                color: active ? "#fff" : "inherit",
              }}
            >
              {PRESETS[key].label}
            </button>
          );
        })}
      </div>

      <div
        style={{
          position: "relative",
          width: 132,
          height: 132,
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
        }}
      >
        <svg
          width="132"
          height="132"
          viewBox="0 0 132 132"
          style={{ transform: "rotate(-90deg)" }}
        >
          <circle
            cx="66"
            cy="66"
            r={radius}
            fill="none"
            stroke="rgba(128, 128, 128, 0.18)"
            strokeWidth="7"
          />
          <circle
            cx="66"
            cy="66"
            r={radius}
            fill="none"
            stroke="var(--fictil-accent, #b84a27)"
            strokeWidth="7"
            strokeLinecap="round"
            strokeDasharray={circumference}
            strokeDashoffset={dashOffset}
            style={{ transition: "stroke-dashoffset 0.35s ease" }}
          />
        </svg>
        <div
          style={{
            position: "absolute",
            textAlign: "center",
            fontVariantNumeric: "tabular-nums",
          }}
        >
          <div style={{ fontSize: 26, fontWeight: 700, letterSpacing: "0.02em" }}>
            {mins}:{secs}
          </div>
          <div style={{ fontSize: 10, opacity: 0.65 }}>
            {completed} done
          </div>
        </div>
      </div>

      <div style={{ display: "flex", gap: 8 }}>
        <button
          type="button"
          onClick={() => {
            if (remaining === 0) setRemaining(total);
            setRunning((r) => !r);
          }}
          style={{
            border: "none",
            borderRadius: 10,
            padding: "6px 16px",
            fontSize: 12,
            fontWeight: 600,
            cursor: "pointer",
            background: "var(--fictil-accent, #b84a27)",
            color: "#fff",
          }}
        >
          {running ? "Pause" : "Start"}
        </button>
        <button
          type="button"
          onClick={() => {
            setRunning(false);
            setRemaining(total);
          }}
          style={{
            border: "1px solid var(--fictil-border, rgba(184, 74, 39, 0.25))",
            borderRadius: 10,
            padding: "6px 12px",
            fontSize: 12,
            fontWeight: 600,
            cursor: "pointer",
            background: "transparent",
            color: "inherit",
          }}
        >
          Reset
        </button>
      </div>
    </main>
  );
}
