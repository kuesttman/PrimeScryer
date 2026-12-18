# ADR 0003 — Comparador puro e plano em dry-run

- **Estado:** proposta, versão 3.1 (2026-12-18, `PSC-16`). Pendente de aprovação do dono.
- **Relacionadas:** `PSC-26`, `PSC-27`, `PSC-28`, [DOMAIN-MODEL.md](../DOMAIN-MODEL.md) seções 8, 9 e 12.

## Contexto

A pergunta do produto é "o que eu tenho, o que falta e o que a fonte oferece". A versão 2 mantinha uma fila incremental, uma prova de inventário por varredura, itens de revisão com estados e planos persistidos. A segunda revisão mostrou que a fila podia publicar fatos velhos, que uma varredura de faceta não prova ausência numa unidade e que a promoção e a reabertura de decisões não fechavam. O Scryer já separa decisão de efeito em Lists (`crates/scryer-application/src/lists/evaluate.rs:64`).

## Decisão

1. **Função pura** `compare(offer, local_facts, decision, policy)`, com os fatos lidos em lote. Cinco vereditos: `owned`, `missing`, `version_differs`, `not_in_catalog` e `uncertain`.
2. **"Falta" só diz o que o catálogo afirma.** `missing` significa que o catálogo local não tem agora arquivo vinculado ao alvo. Nada é inferido de varredura, root ou disco. Sem certeza, o veredito é `uncertain`.
3. **Recalcular por inteiro, sem fila.** Depois de cada ativação, de cada decisão e a pedido, a comparação refaz o snapshot ativo do zero, em lotes de 1 000, com upsert e um único executor por fonte. Lote, fim e falha gravam com CAS em `(running, comparison_run, cursor)`; o cursor começa em 0. Cada linha guarda a rodada que a gravou, e as contagens são somadas por lote e só valem com `complete`. Mudança no catálogo local não dispara nada: a tela mostra a idade e o botão de recalcular.
4. **Decisão antes da heurística, sem cálculo na hora.** Uma linha por `(fonte, offer_key)`: `accept` com alvo, `reject` ou `ignore`. Ela é substituída por upsert e sobrevive aos snapshots e ao arquivamento. Decidir só grava a decisão e volta a comparação a `pending`. Uma rodada cobre todas as decisões feitas enquanto ela esperava e só começa 60 s depois da última.
5. **Revisão é consulta.** A fila é `uncertain` com anti-join nas decisões, na própria instrução, então o item decidido sai na hora. Não há tabela de itens.
6. **Plano não persistido.** O dry-run é uma consulta paginada sobre `in_plan = 1` no snapshot ativo. Ela exclui chaves decididas depois do cálculo e filtra em SQL as facetas desabilitadas, lidas uma vez por requisição. A resposta traz o estado lido na mesma instrução e um aviso quando a comparação não está completa. Não há mutation de execução.
7. **Casamento conservador.** Forma de busca do catálogo local e IMDb do `tvg-id`, com até 6 títulos distintos por forma (o sexto vira ambiguidade). Candidatos guardam só `title_id`, score e motivo, no máximo 5. A confiança é inteira, e o alvo automático exige 95 ou mais com folga de 5. Sem grafia relaxada e sem anime por número absoluto no P0.

## Alternativas descartadas

- **Fila incremental com revisão de sujeira** (versão 2). Tinha o problema ABA e permitia publicação velha; recalcular tudo é correto por construção.
- **Prova de ausência por varredura de faceta** (versão 2). Não cobre a unidade nem o root atual.
- **Itens de revisão imutáveis com estados** (versão 2). A ordem de promoção e reabertura não fechava; uma linha por chave basta no P0.
- **Plano persistido com fingerprint e expiração.** Exige invalidação a cada ativação; calcular na consulta não envelhece escondido.

## Consequências

- Cada veredito e cada precedência da decisão têm teste unitário sobre fatos sintéticos, sem banco.
- A comparação de uma lista grande leva vários ticks. Até terminar, a página marca as linhas da rodada anterior e avisa que é parcial; um cursor de outra rodada é recusado (`CATALOG_COMPARISON_CURSOR_STALE`).
- Decisões seguidas reiniciam a rodada. Fila e plano já as refletem pelo anti-join, mas os vereditos de `accept` só aparecem quando a rodada termina.
- Um operador que corrige o catálogo local precisa pedir o recálculo, ou esperar a próxima sincronização.
- Sair do dry-run exige o gate de direitos de aquisição e ADR nova.
