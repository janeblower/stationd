import "./base.css";
import "./style.css";
import { render } from "@solidjs/web";
import { App } from "./App.tsx";

const root = document.getElementById("root");
if (root) {
  render(() => <App />, root);
}
