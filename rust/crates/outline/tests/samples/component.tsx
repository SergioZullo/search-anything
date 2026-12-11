import React, { useState, memo } from "react";

interface Props {
  title: string;
}

/** A counter button. */
export function Counter({ title }: Props) {
  const [n, setN] = useState(0);
  return <button onClick={() => setN(n + 1)}>{title}: {n}</button>;
}

export const Label = memo(({ text }: { text: string }) => <span>{text}</span>);

export const helper = (x: number) => x * 2;

function plain() {
  return 1;
}

export default function App() {
  return (
    <div>
      <Counter title="clicks" />
    </div>
  );
}
