# BeCopy

Copiador de arquivos multithread em Rust, para Windows, Linux e Redox OS. Ajusta o número de threads à máquina, evita copiar o mesmo conteúdo duas vezes.

![Cópia em andamento na janela](docs/images/window-progress.png)

> **Em desenvolvimento.** O terminal já funciona no Windows e no Linux, e a janela e a integração com o Explorer, no Windows. O Redox OS só foi verificado na compilação.

## O que faz

- **Copia e move com várias threads**, subindo a quantidade só enquanto a velocidade aumenta e recuando quando CPU ou memória apertam.
- **Lê tudo antes de começar** e avisa logo se faltar espaço, não no meio da cópia.
- **Deixa pacotes de fora**: `node_modules`, `.venv`, `__pycache__`, `vendor` e similares. Ao mover, pode excluí-los da origem.
- **Aprende a velocidade dos discos** com um teste de leitura, e já começa a próxima cópia ajustado a eles.
- **Limpa pacotes** de uma pasta, mostrando a lista e o tamanho antes.
- **Vincula arquivos repetidos** por hardlink, comparando o conteúdo.
- **Confere a cópia** relendo o destino do disco.
- **Espera a rede ou o disco voltar** se a conexão cair no meio, e continua de onde parou.
- **Copia arquivos em uso** por outros programas, no Windows.
- **Copia para vários destinos** ao mesmo tempo.
- **Compartilha pastas na rede local** com outros computadores que têm o BeCopy, com ou sem senha.
- **Gera e confere checksums** em MD5, SHA-1, SHA-256 e SHA-512, no formato do `sha256sum`.
- **Exclui com segurança**, gravando dados aleatórios por cima antes.
- **Mostra cada arquivo** e o estado dele, e deixa pular qualquer um durante a cópia.
- **Guarda o histórico** e as pastas de destino favoritas.
- Também copia permissões, cria só a estrutura de pastas e roda um comando no fim.

![Resumo de uma cópia e de uma segunda passada](docs/images/summary.png)

## Plataformas

O motor de cópia é o mesmo em todos os sistemas. O que muda é a integração com cada um.

| Sistema | Hoje | Previsto |
|---|---|---|
| Windows 10 (1607 ou mais novo) e 11, 64 bits | Janela, Explorer e terminal | Instalador |
| Linux, 64 bits | Terminal | Janela |
| Redox OS | Compila, ainda não testado | Terminal, depois janela |

O vínculo de arquivos repetidos depende de o sistema de arquivos aceitar hardlinks. Onde não aceitar, o arquivo é copiado normalmente.

## Instalar

Baixe em [Releases](https://github.com/bcarrilhos/becopy/releases) o ZIP para Windows ou o `.tar.gz` para Linux. No ZIP, `becopy-gui.exe` é o programa com janela e `becopy.exe`, o de terminal. Extraia tudo para uma pasta só. Nenhum precisa de instalação. Se preferir, [compile você mesmo](#compilar).

No Windows, os executáveis ainda não têm assinatura digital, então o SmartScreen deve avisar na primeira vez.

## Usar a janela

Arraste arquivos e pastas para a janela, escolha o destino e clique em Copiar ou Mover. Para gravar em vários destinos ao mesmo tempo, separe com ponto e vírgula. Cada operação abre a própria janela, com gráfico de velocidade, pausa e cancelamento.

![Janela principal](docs/images/window-main.png)

Se houver pacotes ou arquivos que já existem no destino, ele pergunta antes de copiar:

![Pergunta sobre os pacotes encontrados](docs/images/window-packages.png)

### Lista de arquivos

"Mostrar arquivos", na janela de andamento, abre a lista com o estado de cada um. Selecione e clique em Pular (ou tecle Delete) para deixar um arquivo de fora, mesmo que ele já tenha começado: o pedaço copiado é apagado e, ao mover, o original continua na origem.

![Arquivos durante a cópia](docs/images/window-files.png)

Para escolher antes, marque "Ver e editar a lista de arquivos antes de começar" em Nova cópia. Tire o que não quer com Delete e depois confirme.

![Revisão da lista](docs/images/window-review.png)

### Histórico e favoritos

O Histórico guarda as últimas 500 operações feitas pela janela: data, itens escolhidos, destino e resultado. "Fazer de novo" leva os mesmos itens para Nova cópia. Ele fica só no seu computador, em `%LOCALAPPDATA%\becopy\history.tsv`, e pode ser desligado nas Opções.

![Histórico](docs/images/window-history.png)

A estrela ao lado do destino guarda e mostra as pastas favoritas. Elas também aparecem em "Colar arquivos copiados em", no menu da bandeja, se você ligar esse item.

### Limpar pacotes pela janela

Em Limpar pacotes, escolha uma pasta. Ele mostra os pacotes encontrados e o tamanho de cada um, e só exclui depois que você confirmar.

### Bandeja

Fechada a janela principal, o programa continua ao lado do relógio. O menu de lá pausa, cancela e mostra as cópias em andamento, e você escolhe o que mais aparece nele.

![Menu da bandeja](docs/images/window-tray.png)

### Relatório e opções

O que falhar aparece em um relatório, que pode ser salvo em CSV, e dá para tentar de novo só essa parte. As Opções guardam o que fazer com pacotes e arquivos repetidos, a conferência, a fila, os checksums, o desempenho e o comando do fim. Também testam a velocidade dos discos:

![Opções](docs/images/window-options.png)

## Usar pelo Explorer

Em Opções, ligue **Usar nas cópias do Explorer**. Colar, recortar e arrastar arquivos passam a abrir o BeCopy. Ele deixa com o Windows os casos especiais: criar atalhos, arquivos dentro de ZIP ou em celulares e pastas que pedem permissão de administrador. As cópias feitas pelo BeCopy não entram no Ctrl+Z do Explorer.

**Itens no botão direito do Explorer** acrescenta "Copiar com BeCopy…" e "Mover com BeCopy…". No Windows 11, eles ficam em "Mostrar mais opções".

As duas opções valem só para o seu usuário e não pedem administrador. Antes de apagar o programa, desligue as duas. `becopy_explorer.dll` precisa ficar na mesma pasta que `becopy-gui.exe`.

## Fila

Com várias cópias pedidas, uma espera a outra terminar, em vez de disputarem o disco. As perguntas aparecem logo, então dá para responder tudo e sair de perto. **Começar agora** fura a fila, e a opção Fila de cópias a desliga. Mover dentro do mesmo disco não espera, porque termina na hora.

![Cópia esperando a vez na fila](docs/images/window-queue.png)

## Rede local

Cada computador com BeCopy pode mostrar pastas aos outros da mesma rede e copiar das que eles mostram. **Tudo vem desligado e nenhuma pasta é compartilhada até você escolher.**

Em **Rede > Compartilhar**, ligue o que quiser:

- **Aparecer na rede** mostra o computador aos outros como `nomedopc.becopy`.
- **Servidor de arquivos** deixa copiar as pastas da lista, sem poder alterar nada nelas.
- **Senha** é opcional. Sem ela, qualquer um na mesma rede pode copiar.

![Pastas compartilhadas](docs/images/window-share.png)

No outro computador, **Rede > Computadores** mostra quem está visível. Clique duas vezes para abrir, selecione o que quer e clique em Copiar. Quem não aparece na lista ainda abre pelo endereço IP.

![Pasta de outro computador](docs/images/window-network.png)

- O nome `.becopy` só funciona dentro do BeCopy, não no navegador nem no Explorer.
- Usa a porta 24275, TCP e UDP. Ao ligar, o Windows pode perguntar se permite o acesso: aceite em redes privadas. Quem só copia não precisa abrir nada.
- A conexão é cifrada. Com senha, os dois lados provam que a conhecem sem enviá-la, e no disco fica só um hash. Sem senha, não há como saber quem está do outro lado.
- Só atende endereços da rede local. Depois de 16 senhas erradas, o endereço espera um minuto.
- Se a conexão cair, a cópia espera e continua. Pacotes, conflitos, conferência e relatório funcionam como nas outras cópias.
- Ainda não dá para enviar arquivos ao outro computador, mover, vincular repetidos, usar vários destinos nem revisar a lista antes.

## Usar no terminal

![Cópia em andamento no terminal](docs/images/progress.png)

```
becopy ORIGEM [ORIGEM...] DESTINO [opções]
becopy clean PASTA [PASTA...] [--builds] [--confirm]
becopy disks [PASTA...] [--test] [--forget] [--auto-test=on|off]
becopy network [list NOME.becopy | get NOME.becopy/ITEM DESTINO | serve PASTA]
becopy checksum ITEM [ITEM...] [--algorithm=NOME] [--output=ARQUIVO]
becopy check ARQUIVO [ARQUIVO...]
becopy erase ITEM [ITEM...] [--passes=N] [--confirm]
```

`DESTINO` é a pasta que recebe os itens. Alguns exemplos:

```bash
becopy projetos /mnt/backup --skip-packages             # sem node_modules, .venv e afins
becopy fotos videos /mnt/hd --verify --duplicates=link  # confere e vincula repetidos
becopy D:\fotos E:\backup --move                        # move; confere antes de apagar
becopy fotos /mnt/hd --also=/mnt/nas --checksum         # dois destinos, com os hashes gravados
becopy projetos /mnt/hd --after="systemctl suspend"     # roda um comando no fim
```

Rodar de novo copia só o que mudou. `becopy --help` lista todas as opções.

O código de saída é 0 se deu tudo certo, 1 se houve falhas e 2 se o uso estava incorreto. Ctrl+C cancela e apaga os temporários.

### Limpar pacotes

`becopy clean` lista as pastas de pacotes e o tamanho de cada uma. Só exclui com `--confirm`.

![Lista de pacotes encontrados](docs/images/clean.png)

### Checksums e exclusão segura

```bash
becopy checksum fotos             # grava fotos.sha256 ao lado da pasta
becopy check fotos.sha256         # confere se algo mudou
becopy erase segredo.txt          # mostra o que seria excluído
becopy erase segredo.txt --confirm
```

Na janela, essas funções ficam em Ferramentas:

![Ferramentas](docs/images/window-tools.png)

Em SSD e pendrive, o próprio disco pode guardar cópias antigas que nenhum programa alcança. Para esses, criptografar o disco protege mais.

### Rede

```bash
becopy network                                        # computadores visíveis
becopy network list sala.becopy/Fotos                 # o que há na pasta
becopy network get sala.becopy/Fotos /mnt/backup      # copia
becopy network serve ~/Fotos --password               # compartilha até o Ctrl+C
```

A senha vem de `BECOPY_PASSWORD` ou é perguntada.

### Testar os discos

```bash
becopy disks                  # discos da máquina e o que já se sabe deles
becopy disks --test           # testa todos agora
becopy disks E:\ --test       # só o disco de E:
becopy disks --auto-test=off  # não testar discos novos sozinho
```

O teste leva poucos segundos por disco e **só lê** arquivos que já estão nele, sem gravar nada. Precisa achar uns 256 MB em arquivos de 1 MB ou mais. Arquivos que só existem na nuvem ficam de fora, para não serem baixados. Rede não é testada, e no Redox OS o teste ainda não existe.

Ao copiar, um disco desconhecido é testado em segundo plano enquanto as origens são lidas. Uma cópia grande (1 GB ou 2.000 arquivos) espera até 3 segundos pelo resultado. Uma pequena começa na hora, e o teste fica para outra vez. A medida vale por 30 dias.

As medidas ficam em `%LOCALAPPDATA%\becopy\disks.tsv` no Windows e em `~/.local/state/becopy/disks.tsv` no Linux, com o modelo do disco e um hash do número de série.

## Como as threads são ajustadas

O BeCopy começa pelo número de núcleos e pelo tipo de disco, mede a velocidade a cada segundo e só mantém as threads que ajudam.

| Perfil | CPU | Memória da cópia | SSD | HD | USB | Rede |
|---|---|---|---|---|---|---|
| Leve | 60% | até 128 MB | núcleos ÷ 4 (mín. 2) | 1 | 2 | 2 |
| Automático | 88% | até 1 GB | núcleos × 4 (8 a 64) | 2 a 4 | 16 | núcleos × 2 (8 a 32) |
| Máximo | 97% | até 2 GB | núcleos × 8 (16 a 128) | 3 a 6 | 32 | 64 |

Em um disco já testado, a cópia começa com o número de threads em que ele rende, entre 2 e 16. O teste também corrige o tipo: um SSD externo passa a usar a coluna SSD, e um HD externo, a coluna HD. Como ele mede só a leitura, o ajuste durante a cópia continua valendo.

## Quando algo atrapalha a cópia

**A rede caiu ou o disco foi desconectado.** A cópia pausa, avisa e tenta de novo a cada 2 segundos. Quando o mesmo disco volta, ela continua. O arquivo que estava no meio recomeça do zero, e os prontos não são copiados de novo. No terminal, `--no-wait` encerra em vez de esperar.

**Um arquivo está em uso.** No Windows, ele fica para o fim e é lido de uma cópia de sombra do disco. Isso exige administrador, então o Windows pede permissão uma vez, só se houver algum arquivo assim. Se você recusar, ele aparece no relatório. Funciona em discos locais NTFS. Na janela já vem ligado, e no terminal é `--locked-files`.

**São vários destinos.** Cada um tem as próprias threads, e um destino com falha não para os outros. A origem é lida uma vez para cada destino.

## Antes de confiar seus dados

O projeto é novo. Comece com arquivos que tenham backup.

- **A exclusão de pacotes é definitiva**, sem Lixeira.
- **Hardlink:** editar um arquivo vinculado altera os outros iguais a ele.
- **Links simbólicos** são recriados no Linux. No Windows, links e junções não são copiados e aparecem no relatório.
- **Dono e ACLs** só são copiados com `--permissions` ou a opção da janela. O dono exige administrador. Outros atributos estendidos não são copiados.
- **A exclusão segura é definitiva**, sem Lixeira.
- **Compartilhar sem senha** deixa as pastas escolhidas abertas a todos na mesma rede. Em redes que não são suas, use senha ou desligue.
- **O comando do fim** roda com as suas permissões. Use só comandos em que você confia.

Estas regras o código não pode quebrar:

1. Um arquivo existente só é substituído quando o novo está completo.
2. Ao mover entre discos, a origem só é apagada depois de conferir o destino.
3. Nada é criado por cima de um arquivo que a leitura inicial não viu.
4. A exclusão de pacotes não segue links nem sai da pasta do pacote.
5. A exclusão segura não segue links nem sobrescreve um arquivo que ainda tem outro nome (hardlink).
6. Com vários destinos, a origem só é movida depois que todas as outras cópias deram certo.
7. O servidor de arquivos nunca grava e nunca sai das pastas compartilhadas.

## Compilar

Com o [Rust](https://rustup.rs) 1.89 ou mais novo:

```bash
cargo build --release   # target/release/becopy e, no Windows, becopy-gui.exe e becopy_explorer.dll
cargo test --release
```

| Arquivo | Papel |
|---|---|
| `src/plan.rs` | Lê as origens e monta o plano, sem tocar no destino |
| `src/job.rs` | Executa o plano com várias threads |
| `src/files.rs` | Lista dos arquivos da operação, com o estado de cada um |
| `src/group.rs` | Copia para vários destinos ao mesmo tempo |
| `src/place.rs` | Reconhece um disco que caiu e voltou |
| `src/checksum.rs` | Gera e confere arquivos de checksum |
| `src/erase.rs` | Exclusão segura |
| `src/after.rs` | Roda o comando do fim |
| `src/tuner.rs` | Decide quantas threads usar |
| `src/probe.rs` | Mede a velocidade de leitura de um disco |
| `src/disks.rs` | Guarda as medidas e testa discos novos em segundo plano |
| `src/operation.rs` | Junta leitura, perguntas e cópia, para a janela |
| `src/queue.rs` | Fila de operações |
| `src/settings.rs` | Preferências da janela |
| `src/history.rs` | Histórico das operações |
| `src/eta.rs` | Calcula o tempo que falta |
| `src/net/` | Rede local: descoberta, conexão cifrada, servidor e cópia |
| `src/packages.rs` | Reconhece, mede e exclui pastas de pacotes |
| `src/platform/` | O que muda entre Windows, Linux e Redox OS |
| `src/main.rs`, `src/cli.rs` | Programa de terminal |
| `src/gui/` | Janela do Windows |
| `src/explorer.rs` | Registro da extensão do Explorer e pedidos dela |
| `explorer/` | Extensão do Explorer, uma DLL |
| `tests/` | Testes de ponta a ponta |

## Contribuir

Issues são bem-vindas desde já. Ajuda especialmente:

- relatos de uso no Windows, no Linux e no Redox OS, com HD, SSD, USB e rede;
- medições contra Explorer, Robocopy, TeraCopy, `cp` e `rsync`;
- sugestões de pastas de pacotes a reconhecer;
- tradução da interface, hoje só em português.

Antes de enviar, rode `cargo fmt`, `cargo clippy --all-targets` e `cargo test`. Nomes de arquivos, funções e opções ficam em inglês. Mudança que toque nas regras acima precisa vir com teste.

## Licença

[MIT](LICENSE).
