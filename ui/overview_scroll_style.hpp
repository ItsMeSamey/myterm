#pragma once
#include <QProxyStyle>
#include <QStyleOptionSlider>
#include <QScrollBar>
#include <QPainter>
#include <cmath>

// Applied only to the overview's real QScrollBar. The terminal's independent
// three-pixel scrollback indicator and its selection gestures are untouched.
class OverviewScrollStyle final:public QProxyStyle {
 static bool slimBar(const QWidget *w){return qobject_cast<const QScrollBar*>(w)!=nullptr;}
 static constexpr int barExtent=6,thumbMinimum=24;
 static QColor mix(QColor a,QColor b,qreal t){
  return QColor::fromRgbF(a.redF()+(b.redF()-a.redF())*t,a.greenF()+(b.greenF()-a.greenF())*t,a.blueF()+(b.blueF()-a.blueF())*t);
 }
 static qreal luminance(QColor c){
  auto linear=[](qreal v){return v<=.04045?v/12.92:std::pow((v+.055)/1.055,2.4);};
  return .2126*linear(c.redF())+.7152*linear(c.greenF())+.0722*linear(c.blueF());
 }
 static qreal contrast(QColor a,QColor b){auto x=luminance(a),y=luminance(b);return (qMax(x,y)+.05)/(qMin(x,y)+.05);}
 static void glossyThumb(QPainter *p,const QRect &r,const QStyleOptionSlider &s,bool hot){
  if(r.isEmpty())return;
  const QColor base=s.palette.color(QPalette::Window),text=s.palette.color(QPalette::Text);
  QColor thumb=s.palette.color(hot?QPalette::Highlight:QPalette::Mid);
  if(contrast(thumb,base)<1.5)thumb=mix(thumb,text,.5);
  if(contrast(thumb,base)<1.5)thumb=text;
  const QColor glossy=mix(thumb,text,.22);
  QLinearGradient g(r.topLeft(),s.orientation==Qt::Horizontal?QPointF(r.left(),r.y()+r.height()):QPointF(r.x()+r.width(),r.top()));
  g.setColorAt(0,contrast(glossy,base)>=1.5?glossy:thumb);g.setColorAt(.45,thumb);g.setColorAt(1,thumb);
  p->fillRect(r,g);
 }
 static QRect barRect(const QStyleOptionSlider &s,SubControl control){
  const bool horizontal=s.orientation==Qt::Horizontal;
  const int length=horizontal?s.rect.width():s.rect.height();
  if(length<=0)return {};
  const qint64 range=qint64(s.maximum)-s.minimum;
  const qint64 page=qMax(0,s.pageStep);
  int thumb=length;
  if(range>0){
   const int proportional=int(qint64(length)*page/(range+page));
   thumb=qBound(qMin(thumbMinimum,length),proportional,length);
  }
  const int position=QStyle::sliderPositionFromValue(s.minimum,s.maximum,s.sliderPosition,length-thumb,s.upsideDown);
  const auto part=[&](int start,int n){
   return horizontal?QRect(s.rect.x()+start,s.rect.y(),n,s.rect.height()):
                     QRect(s.rect.x(),s.rect.y()+start,s.rect.width(),n);
  };
  if(control==SC_ScrollBarGroove)return s.rect;
  if(control==SC_ScrollBarSlider)return part(position,thumb);
  if(control==SC_ScrollBarSubPage||control==SC_ScrollBarAddPage){
   const bool before=(control==SC_ScrollBarSubPage)!=s.upsideDown;
   return before?part(0,position):part(position+thumb,length-position-thumb);
  }
  return {};
 }
public:
 using QProxyStyle::QProxyStyle;
 static constexpr int extent(){return barExtent;}
 QRect subControlRect(ComplexControl cc,const QStyleOptionComplex *o,SubControl sub,const QWidget *w=nullptr)const override{
  if(cc==CC_ScrollBar&&slimBar(w))
   if(const auto *s=qstyleoption_cast<const QStyleOptionSlider*>(o))return barRect(*s,sub);
  return QProxyStyle::subControlRect(cc,o,sub,w);
 }
 SubControl hitTestComplexControl(ComplexControl cc,const QStyleOptionComplex *o,const QPoint &pt,const QWidget *w=nullptr)const override{
  if(cc==CC_ScrollBar&&slimBar(w))
   if(const auto *s=qstyleoption_cast<const QStyleOptionSlider*>(o)){
    for(auto sub:{SC_ScrollBarSlider,SC_ScrollBarSubPage,SC_ScrollBarAddPage})
     if(barRect(*s,sub).contains(pt))return sub;
    return SC_None;
   }
  return QProxyStyle::hitTestComplexControl(cc,o,pt,w);
 }
 void drawComplexControl(ComplexControl cc,const QStyleOptionComplex *o,QPainter *p,const QWidget *w=nullptr)const override{
  if(cc==CC_ScrollBar&&slimBar(w))
   if(const auto *s=qstyleoption_cast<const QStyleOptionSlider*>(o)){
    p->fillRect(s->rect,s->palette.window());
    if(s->minimum<s->maximum){
     const bool hot=(s->activeSubControls&SC_ScrollBarSlider)&&(s->state&(State_MouseOver|State_Sunken));
     glossyThumb(p,barRect(*s,SC_ScrollBarSlider),*s,hot);
    }
    return;
   }
  QProxyStyle::drawComplexControl(cc,o,p,w);
 }
 int pixelMetric(PixelMetric metric,const QStyleOption*o=nullptr,const QWidget*w=nullptr)const override{
  if(slimBar(w)){if(metric==PM_ScrollBarExtent)return barExtent;if(metric==PM_ScrollBarSliderMin)return thumbMinimum;}
  
  return QProxyStyle::pixelMetric(metric,o,w);
 }
 QSize sizeFromContents(ContentsType type,const QStyleOption *o,const QSize &s,const QWidget *w=nullptr)const override{
  if(type==CT_ScrollBar&&slimBar(w))if(const auto *bar=qstyleoption_cast<const QStyleOptionSlider*>(o))
   return bar->orientation==Qt::Vertical?QSize(barExtent,s.height()):QSize(s.width(),barExtent);
  return QProxyStyle::sizeFromContents(type,o,s,w);
 }
};
