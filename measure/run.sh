set -e
mkdir -p $HOME/m && (cd $HOME/m && npm install --no-audit --no-fund --loglevel=error puppeteer-core)
google-chrome --version
# Two of the four processors, as on a weaker computer.
DEPS=$HOME/m timeout 2000 taskset -c 0,1 node measure/run.mjs
