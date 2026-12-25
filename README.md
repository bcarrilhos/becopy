# BeCopy

Copiador de arquivos multithread em Rust, para Windows, Linux e Redox OS. Ajusta o número de threads à máquina, evita copiar o mesmo conteúdo duas vezes.

> **Em desenvolvimento.** O código e a primeira versão para baixar ainda não foram publicados. Esta página descreve o que o BeCopy se propõe a fazer.

## O que faz

- **Copia e move com várias threads**, subindo a quantidade só enquanto a velocidade aumenta e recuando quando CPU ou memória apertam.
- **Funciona junto com o Explorer** no Windows: você copia, cola e arrasta como sempre. Dá para desligar a integração quando quiser.
- **Lê tudo antes de começar** e faz as perguntas de uma vez, não no meio da cópia.
- **Roda várias operações ao mesmo tempo**, cada uma com pausar e cancelar.
- **Deixa pacotes de fora**: `node_modules`, `.venv`, `__pycache__`, `vendor` e similares. Ao mover, pode excluí-los da origem.
- **Limpa pacotes** de uma pasta, mostrando a lista e o tamanho antes.
- **Vincula arquivos repetidos** por hardlink, comparando o conteúdo.
- **Confere a cópia** relendo o destino do disco.

## Plataformas

O motor de cópia é o mesmo em todos os sistemas. O que muda é a integração com cada um.

| Sistema | Uso previsto |
|---|---|
| Windows 10 (1607 ou mais novo) e 11, 64 bits | Janela, integração com o Explorer e terminal |
| Linux | Terminal primeiro; janela e gerenciadores de arquivos depois |
| Redox OS | Terminal primeiro; janela depois |

O vínculo de arquivos repetidos depende de o sistema de arquivos aceitar hardlinks. Onde não aceitar, o arquivo é copiado normalmente.

## Instalar

As versões serão publicadas em [Releases](https://github.com/bcarrilhos/becopy/releases).

No Windows, o executável não terá assinatura digital no início, então o SmartScreen deve avisar na primeira vez. Se você usa TeraCopy ou Ultracopier, desligue a integração deles com o Explorer para evitar conflito.

## Como as threads são ajustadas

O BeCopy começa pelo número de núcleos e pelo tipo de disco, mede a velocidade a cada segundo e só mantém as threads que ajudam.

| Perfil | CPU | Memória da cópia | SSD | HD | Rede |
|---|---|---|---|---|---|
| Leve | 60% | até 128 MB | núcleos ÷ 4 (mín. 2) | 1 | 2 |
| Automático | 88% | até 1 GB | núcleos × 4 (8 a 64) | 2 a 4 | núcleos × 2 (8 a 32) |
| Máximo | 97% | até 2 GB | núcleos × 8 (16 a 128) | 3 a 6 | 64 |

## Limites da integração com o Explorer

Estes casos seguem com a cópia padrão do Windows:

- arquivos de dentro de ZIP, de celulares e outros que não são arquivos comuns;
- pastas que exigem administrador, como Arquivos de Programas;
- criação de atalhos e exclusões;
- cópias que outros programas fazem por conta própria.

## Antes de confiar seus dados

O projeto é novo. Comece com arquivos que tenham backup.

- **A exclusão de pacotes é definitiva**, sem Lixeira.
- **Hardlink:** editar um arquivo vinculado altera os outros iguais a ele.
- **Desfazer** no Explorer não alcança o que o BeCopy copiou ou moveu.
- **Links simbólicos e junções** não são copiados e aparecem no relatório.

Estas regras o código não pode quebrar:

1. Um arquivo existente só é substituído quando o novo está completo.
2. Ao mover entre discos, a origem só é apagada depois de conferir o destino.
3. Nada é criado por cima de um arquivo que a leitura inicial não viu.
4. A exclusão de pacotes não segue links nem sai da pasta do pacote.

## Contribuir

Issues são bem-vindas desde já. Ajuda especialmente:

- casos de uso no Windows, no Linux e no Redox OS, com HD, SSD, USB e rede;
- medições contra Explorer, Robocopy, TeraCopy, `cp` e `rsync`;
- sugestões de pastas de pacotes a reconhecer;
- tradução da interface, hoje só em português.

As instruções de compilação e testes entram junto com o código. Mudança que toque nas quatro regras acima precisa vir com teste.

## Licença

[MIT](LICENSE).
