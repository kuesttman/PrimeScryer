# ADR 0003 — Comparador puro e plano em dry-run

- **Estado:** proposta, versão 2 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-26`, `PSC-27`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 11, 12, 13 e 14.

## Contexto

A pergunta do produto é "o que eu tenho, o que falta e o que a fonte oferece". Um enum único mistura fatos independentes e tende a tratar "não sei" como "falta". Isso é perigoso com root desmontado, ilegível ou sem inventário recente: o acervo inteiro pareceria faltante.

O Scryer já separa decisão de efeito em Lists (`evaluate`, `crates/scryer-application/src/lists/evaluate.rs:64`) e já usa prévia com fingerprint em renomeação e mudança de local (`crates/scryer-application/src/library/rename.rs:160`, `crates/scryer-application/src/location/preview.rs:498`). `library_root_state` devolve erro para root ilegível (`crates/scryer-application/src/library/scan/title_scan.rs:149-154`), e `movie_availability_decision` depende de `now` (`crates/scryer-application/src/acquisition/targets.rs:200-208`).

A revisão da versão 1 mostrou que a fila podia perder sujeira, que faltava prova de ausência, que a revisão podia perder a evidência e que uma decisão podia ser reaplicada à oferta errada.

## Decisão

1. **Função pura por dimensões**, com `now` explícito: expectativa, posse, qualidade, oferta, elegibilidade e workflow. Os fatos são lidos em lote antes da chamada.
2. **Tabela de decisão total**, primeira linha que vale. Posse `unknown_access` ou expectativa `unknown` dão `uncertain`. Rótulo faltante só com `absent_confirmed`.
3. **Prova de ausência.** `absent_confirmed` exige root `Populated` e uma varredura de biblioteca da faceta terminada depois de o root ficar disponível. Root ausente, vazio ou ilegível, ou inventário sem prova, dão `unknown_access`.
4. **Fila sem perda.** Enfileirar sobe `dirty_revision`; o worker só remove a linha se a revisão lida continua a mesma. Cursor de eventos e enfileiramento na mesma transação. Gatilhos de tempo (`recheck_at`), de estado de root e de ajustes da fonte, e uma convergência diária limitada.
5. **Casamento determinístico e limitado.** Leitor estreito com no máximo K + 1 títulos por chave (excesso = ambiguidade), IDs externos por `title_external_ids`, sem faixa relaxada no P0, aritmética inteira, teto 94 para filme sem ano e faixas fixas (≥ 95 aprova; 80 a 94 revisa; < 80 não casa). Publicação condicionada a `match_revision`.
6. **Decisão humana imutável.** Resolver grava a decisão uma vez. Reabrir marca `revoked` e cria item novo; decidir de novo marca a anterior `replaced`. Índices únicos garantem uma decisão efetiva e um item aberto por oferta lógica. A decisão só se aplica com a mesma entrada de casamento e alvo existente.
7. **Evidência própria.** Item de revisão e item de plano guardam `evidence_json` saneado com o que a tela mostrou. A poda nunca remove linha referenciada por item aberto ou plano vivo.
8. **Referências ao upstream.** Efeito definido por evento e por tabela; varredura de órfãos independente de snapshot; lacuna do cursor reinicia as varreduras.
9. **Plano em dry-run.** Escopo, itens e fingerprint; `draft`, `stale`, `expired`, `discarded`; até 2 500 itens; sem execução (`CATALOG_SOURCE_PLAN_EXECUTION_UNAVAILABLE`). Sair do dry-run exige o gate de direitos de aquisição e ADR nova.
10. **Elegibilidade conservadora.** `permitted_by_config` só com modo `permitted` na fonte e variante `direct_file`. HLS, DASH e canal ao vivo nunca são elegíveis.

## Alternativas descartadas

- **Enum único de estado.** Esconde fatos simultâneos e confunde "não sei" com "falta".
- **Ausência = "sem arquivo no catálogo".** Um root recém-montado ou uma varredura pendente virariam faltantes em massa.
- **`ON CONFLICT DO NOTHING` sem revisão.** Uma marcação feita durante o cálculo se perde quando o worker remove a linha.
- **Faixa relaxada de grafia na aprovação automática.** Sem recuperação limitada, custa pares título × oferta.
- **Reabrir a mesma linha de decisão.** Sobrescreve a decisão e deixa a precedência indefinida.
- **Comparação em SQL.** Regras duplicadas em dois dialetos e sem teste unitário.

## Consequências

- Cada linha da tabela de decisão tem teste unitário sobre fatos sintéticos, sem banco.
- Um operador com root desmontado, ou sem varredura recente, vê "incerto", não uma onda de faltantes.
- Um filme casado só pela forma de busca, sem duração, vai para revisão (score 94). É conservador por desenho.
- A convergência diária e as varreduras escrevem só quando processam linhas; o tick ocioso não escreve.
- O executor do P1 recalcula o fingerprint do plano antes de agir e recusa com `CATALOG_SOURCE_PLAN_STALE`.
