#compdef mkgh

# 登録したリポジトリを候補にする。ファイルを直接読むので、mkghを起動せず、登録の変更もすぐ反映される
_mkgh_repositories() {
    local file="${XDG_CONFIG_HOME:-$HOME/.config}/mkgh/repos" line expl
    local -aU names
    if [[ -r $file ]]; then
        while read -r line || [[ -n $line ]]; do
            [[ $line == [[:alnum:]._-]##/[[:alnum:]._-]## ]] && names+=("$line")
        done < "$file"
    fi
    _wanted repositories expl '登録したリポジトリ' compadd -a names
}

_mkgh_commands() {
    local -a commands=('completion:シェルの補完スクリプトを出力する')
    _describe -t commands 'コマンド' commands
}

# コマンドは最初の引数でだけ使える
_mkgh_targets() {
    local -a kinds=('repositories::_mkgh_repositories')
    (( CURRENT == 2 )) && kinds+=('commands::_mkgh_commands')
    _alternative $kinds
}

_mkgh() {
    setopt localoptions extendedglob
    if (( CURRENT > 2 )) && [[ $words[2] == completion ]]; then
        (( CURRENT == 3 )) && _values 'シェル' zsh
        return
    fi
    _arguments -s -S \
        '(-i --interval -h --help -V --version)'{-i+,--interval=}'[更新間隔（秒、15以上）]:秒: ' \
        '(- : *)'{-h,--help}'[使い方を表示する]' \
        '(- : *)'{-V,--version}'[版を表示する]' \
        '::リポジトリ:_mkgh_targets'
}

# fpathから読まれたときはそのまま補完し、sourceされたときは登録だけする
if [[ $funcstack[1] == _mkgh ]]; then
    _mkgh "$@"
else
    compdef _mkgh mkgh
fi
