import { Show } from "solid-js";
import { Chains } from "./chains.jsx";
import { route } from "./nav.js";
import { Router } from "./router.jsx";

export function Path(props) {
  return (
    <Show when={route().rest[0] === "route"} fallback={<Chains guard={props.guard} />}>
      <Router />
    </Show>
  );
}
