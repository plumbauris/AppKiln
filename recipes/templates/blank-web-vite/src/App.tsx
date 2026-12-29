import { useEffect, useState } from "react";

const STORAGE_KEY = "appkiln.blank-web-vite.notes";

export default function App() {
  const [text, setText] = useState(() => {
    try {
      return localStorage.getItem(STORAGE_KEY) ?? "";
    } catch {
      return "";
    }
  });

  useEffect(() => {
    try {
      localStorage.setItem(STORAGE_KEY, text);
    } catch {
      // Ignore storage errors in restricted environments.
    }
  }, [text]);

  return (
    <main
      style={{
        fontFamily: "system-ui, -apple-system, sans-serif",
        maxWidth: 680,
        margin: "48px auto",
        padding: "0 24px",
        lineHeight: 1.5,
      }}
    >
      <h1>Blank Web App</h1>
      <p>
        Ready to customize with AppKiln. Notes typed below persist locally in
        your app sandbox.
      </p>
      <textarea
        value={text}
        onChange={(e) => setText(e.target.value)}
        placeholder="Write a note..."
        rows={8}
        style={{
          width: "100%",
          padding: 12,
          borderRadius: 8,
          border: "1px solid #cbd5e1",
          fontSize: 14,
        }}
      />
    </main>
  );
}
