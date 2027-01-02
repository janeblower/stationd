import type { JSX } from "@solidjs/web";
import { Dynamic } from "@solidjs/web";
import { For, Show } from "solid-js";
import { Editor } from "../editor.tsx";
import { href, route, TABS } from "../nav.ts";
import { Talks } from "../talks.tsx";
import { Wifi } from "../wifi.tsx";
import { Chains } from "./chains.tsx";
import { Character } from "./character.tsx";
import { LimitsPage } from "./limits.tsx";
import { LivePage } from "./live.tsx";
import { Raw } from "./raw.tsx";
import { Routes } from "./routes.tsx";
import { System } from "./system.tsx";
import { VoicePage } from "./voice.tsx";

type Page = { title: string; about: string; view: () => JSX.Element };

const PAGES: Record<string, Page> = {
  talks: { title: "Разговоры и журнал", about: "Что колонка услышала и что сделала, по шагам", view: Talks },
  live: { title: "Gemini Live", about: "Живой голосовой разговор по отдельному слову активации", view: LivePage },
  chains: { title: "Цепочки", about: "Кто распознаёт речь, отвечает и говорит, и кто кого заменяет", view: Chains },
  routes: { title: "Маршруты", about: "Правила для фраз и выбор навыков до ответа модели", view: Routes },
  editor: { title: "Редактор навыков", about: "Файлы навыков: описание и скрипты", view: Editor },
  character: { title: "Характер", about: "Как отвечает своя модель", view: Character },
  voice: { title: "Голос и фразы", about: "Шёпот, громкость, темп и слова, пока ответ готовится", view: VoicePage },
  limits: { title: "Лимиты и балансы", about: "Сервисы с ключами: деньги, запросы, удаление", view: LimitsPage },
  wifi: { title: "Wi-Fi", about: "Сети колонки и точка настройки", view: Wifi },
  system: { title: "Система", about: "Часовой пояс, слово активации, подсветка, тема, выход", view: System },
  raw: { title: "config.json", about: "Все настройки одним текстом", view: Raw },
};

const pageOf = (rest: ReadonlyArray<string>): Page | undefined => {
  const id = rest[0] ?? "";
  return Object.hasOwn(PAGES, id) ? PAGES[id] : undefined;
};

export const moreTitle = (rest: ReadonlyArray<string>): string => pageOf(rest)?.title ?? TABS.more;

export function MorePage(): JSX.Element {
  return (
    <Show
      when={pageOf(route().rest)}
      fallback={
        <section>
          <h1>{TABS.more}</h1>
          <p class="hint">Для обычной жизни это не нужно: всё работает и так.</p>
          <nav class="card flush" aria-label={TABS.more}>
            <For each={Object.entries(PAGES)}>
              {([id, p]) => (
                <a class="li" href={href("more", id)}>
                  <span class="grow">
                    <b>{p.title}</b>
                    <span class="hint block">{p.about}</span>
                  </span>
                  <span class="hint" aria-hidden="true">
                    ›
                  </span>
                </a>
              )}
            </For>
          </nav>
        </section>
      }
    >
      {(page) => (
        <section>
          <a class="crumbs" href="#more">
            ← {TABS.more}
          </a>
          <h1>{page().title}</h1>
          <Dynamic component={page().view} />
        </section>
      )}
    </Show>
  );
}
